//! Support code for the harness crates molde generates (SPEC.md §5.4). Copied verbatim into each
//! one as `src/support.rs`; molde-diff also compiles it in its own tests.
//!
//! A harness binary runs one (function, rebuild) pair per invocation:
//!
//! ```text
//! molde-harness <target index> <rebuild> <cases> <seed> <timeout ms> <progress file>
//! ```
//!
//! Each case calls the original and the rebuild on the same generated input, each in a thread
//! of its own with a deadline, and compares what they did: returned a value (rendered by
//! [`Observe`]), panicked, or did not finish in time. The first case where they differ ends the
//! run. Before each call, the input and the side are written to the progress file, so that if
//! the process dies (a stack overflow, an abort), molde knows which call killed it. The last
//! line on stdout is the result, as JSON.

#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::{Debug, Write as _};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestError, TestRng, TestRunner};

/// Hung calls tolerated in one run. Each leaves a thread behind, which may keep a core busy.
const MAX_HUNG: u32 = 4;
/// Stack size of the threads that run calls.
const STACK: usize = 16 * 1024 * 1024;

/// Renders a value canonically: equal values give equal text, whatever their hashing order.
pub trait Observe {
    fn observe(&self, out: &mut String);
}

/// The canonical text of a value.
pub fn observe<T: Observe + ?Sized>(value: &T) -> String {
    let mut out = String::new();
    value.observe(&mut out);
    out
}

macro_rules! by_debug {
    ($($t:ty),*) => {$(
        impl Observe for $t {
            fn observe(&self, out: &mut String) {
                let _ = write!(out, "{self:?}");
            }
        }
    )*};
}

// Floats by `Debug` too: every NaN prints `NaN`, and `-0.0` stays apart from `0.0`.
by_debug!(
    bool, char, i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64, str,
    String
);

impl Observe for () {
    fn observe(&self, out: &mut String) {
        out.push_str("()");
    }
}

impl<T: Observe + ?Sized> Observe for &T {
    fn observe(&self, out: &mut String) {
        (**self).observe(out);
    }
}

fn sequence<'a, T: Observe + 'a>(items: impl IntoIterator<Item = &'a T>, out: &mut String) {
    out.push('[');
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        item.observe(out);
    }
    out.push(']');
}

/// `{a, b}`, with the items sorted by their text: for collections without an order.
fn unordered(mut items: Vec<String>, out: &mut String) {
    items.sort();
    out.push('{');
    out.push_str(&items.join(", "));
    out.push('}');
}

impl<T: Observe> Observe for [T] {
    fn observe(&self, out: &mut String) {
        sequence(self, out);
    }
}

impl<T: Observe, const N: usize> Observe for [T; N] {
    fn observe(&self, out: &mut String) {
        sequence(self, out);
    }
}

impl<T: Observe> Observe for Vec<T> {
    fn observe(&self, out: &mut String) {
        sequence(self, out);
    }
}

impl<T: Observe> Observe for Option<T> {
    fn observe(&self, out: &mut String) {
        match self {
            None => out.push_str("None"),
            Some(v) => {
                out.push_str("Some(");
                v.observe(out);
                out.push(')');
            }
        }
    }
}

impl<T: Observe, E: Observe> Observe for Result<T, E> {
    fn observe(&self, out: &mut String) {
        let (name, inner): (&str, &dyn Fn(&mut String)) = match self {
            Ok(v) => ("Ok(", &|out| v.observe(out)),
            Err(e) => ("Err(", &|out| e.observe(out)),
        };
        out.push_str(name);
        inner(out);
        out.push(')');
    }
}

impl<K: Observe, V: Observe, S> Observe for HashMap<K, V, S> {
    fn observe(&self, out: &mut String) {
        let entries = self
            .iter()
            .map(|(k, v)| format!("{}: {}", observe(k), observe(v)))
            .collect();
        unordered(entries, out);
    }
}

impl<T: Observe, S> Observe for HashSet<T, S> {
    fn observe(&self, out: &mut String) {
        unordered(self.iter().map(|v| observe(v)).collect(), out);
    }
}

impl<K: Observe, V: Observe> Observe for BTreeMap<K, V> {
    fn observe(&self, out: &mut String) {
        out.push('{');
        for (i, (k, v)) in self.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            k.observe(out);
            out.push_str(": ");
            v.observe(out);
        }
        out.push('}');
    }
}

impl<T: Observe> Observe for BTreeSet<T> {
    fn observe(&self, out: &mut String) {
        out.push('{');
        for (i, v) in self.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            v.observe(out);
        }
        out.push('}');
    }
}

macro_rules! tuple {
    ($($name:ident)+) => {
        impl<$($name: Observe),+> Observe for ($($name,)+) {
            #[allow(non_snake_case)]
            fn observe(&self, out: &mut String) {
                let ($($name,)+) = self;
                let items = [$(observe($name)),+];
                out.push('(');
                out.push_str(&items.join(", "));
                if items.len() == 1 {
                    out.push(',');
                }
                out.push(')');
            }
        }
    };
}

tuple!(A);
tuple!(A B);
tuple!(A B C);
tuple!(A B C D);
tuple!(A B C D E);
tuple!(A B C D E F);
tuple!(A B C D E F G);
tuple!(A B C D E F G H);
tuple!(A B C D E F G H I);
tuple!(A B C D E F G H I J);
tuple!(A B C D E F G H I J K);
tuple!(A B C D E F G H I J K L);

/// What one call did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Obs {
    /// It returned this value, rendered by [`Observe`].
    Value(String),
    /// It panicked, with this message if the payload is a string.
    Panic(Option<String>),
    /// It did not return before the deadline.
    Timeout,
}

impl Obs {
    /// Whether two calls behaved the same: equal values, or both panicked (whatever the
    /// messages), or both timed out.
    pub fn agrees(&self, other: &Obs) -> bool {
        match (self, other) {
            (Obs::Value(a), Obs::Value(b)) => a == b,
            (Obs::Panic(_), Obs::Panic(_)) | (Obs::Timeout, Obs::Timeout) => true,
            _ => false,
        }
    }

    fn json(&self) -> String {
        match self {
            Obs::Value(v) => format!("{{\"value\":{}}}", json_string(v)),
            Obs::Panic(Some(m)) => format!("{{\"panic\":{}}}", json_string(m)),
            Obs::Panic(None) => "{\"panic\":null}".to_owned(),
            Obs::Timeout => "\"timeout\"".to_owned(),
        }
    }
}

/// A JSON string literal.
pub fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> Option<String> {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
}

/// Strings of up to `max` characters: mostly printable ASCII, sometimes any Unicode, sometimes
/// a mix of both.
pub fn string(max: usize) -> BoxedStrategy<String> {
    let ascii = proptest::char::range(' ', '~');
    let unicode = any::<char>();
    let mixed = prop_oneof![
        3 => proptest::char::range(' ', '~'),
        1 => any::<char>(),
    ];
    let chars = prop_oneof![
        3 => proptest::collection::vec(ascii, 0..=max),
        1 => proptest::collection::vec(unicode, 0..=max),
        1 => proptest::collection::vec(mixed, 0..=max),
    ];
    chars.prop_map(|v| v.into_iter().collect()).boxed()
}

macro_rules! integers {
    ($($name:ident: $t:ty, $low:expr;)*) => {$(
        /// Integers: uniform over the type, small ones near zero, and the extremes, which
        /// uniform sampling almost never reaches.
        pub fn $name() -> BoxedStrategy<$t> {
            let high = (<$t>::MAX as u128).min(1000) as $t;
            prop_oneof![
                4 => any::<$t>(),
                4 => $low..=high,
                1 => Just(0 as $t),
                1 => Just(<$t>::MIN),
                1 => Just(<$t>::MAX),
            ]
            .boxed()
        }
    )*};
}

integers! {
    int_u8: u8, 0; int_u16: u16, 0; int_u32: u32, 0; int_u64: u64, 0; int_u128: u128, 0;
    int_usize: usize, 0;
    int_i8: i8, i8::MIN; int_i16: i16, -1000; int_i32: i32, -1000; int_i64: i64, -1000;
    int_i128: i128, -1000; int_isize: isize, -1000;
}

/// One pair's settings, from the command line.
pub struct Run {
    pub cases: u32,
    pub seed: u64,
    pub timeout: Duration,
    pub progress: PathBuf,
    hung: Cell<u32>,
}

impl Run {
    pub fn new(cases: u32, seed: u64, timeout: Duration, progress: PathBuf) -> Self {
        Self {
            cases,
            seed,
            timeout,
            progress,
            hung: Cell::new(0),
        }
    }

    /// Runs `f` in a thread of its own and waits for it until the deadline.
    pub fn call<F>(&self, f: F) -> Obs
    where
        F: FnOnce() -> String + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || {
                let _ = tx.send(f());
            });
        let Ok(handle) = spawned else {
            return Obs::Panic(Some("molde: cannot start a thread".to_owned()));
        };
        match rx.recv_timeout(self.timeout) {
            Ok(value) => {
                let _ = handle.join();
                Obs::Value(value)
            }
            Err(RecvTimeoutError::Disconnected) => match handle.join() {
                Err(payload) => Obs::Panic(panic_message(&*payload)),
                Ok(()) => Obs::Panic(None),
            },
            Err(RecvTimeoutError::Timeout) => {
                // The thread cannot be killed: it is left behind.
                self.hung.set(self.hung.get() + 1);
                Obs::Timeout
            }
        }
    }

    fn mark(&self, side: &str, input: &str) {
        let _ = std::fs::write(&self.progress, format!("{side}\n{input}"));
    }

    fn rng(&self) -> TestRng {
        // SplitMix64, to spread the seed over the 32 bytes ChaCha takes.
        let mut state = self.seed;
        let mut bytes = [0u8; 32];
        for chunk in bytes.chunks_mut(8) {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            chunk.copy_from_slice(&z.to_le_bytes());
        }
        TestRng::from_seed(RngAlgorithm::ChaCha, &bytes)
    }

    /// Compares the original and a rebuild on `cases` inputs from `strategy`. Returns the
    /// result line.
    pub fn pair<S>(
        &self,
        strategy: S,
        orig: impl Fn(&S::Value) -> Obs,
        rebuild: impl Fn(&S::Value) -> Obs,
    ) -> String
    where
        S: Strategy,
        S::Value: Debug,
    {
        let config = Config {
            cases: self.cases,
            // Shrinking comes with T3.2: for now, the first divergence found is reported.
            max_shrink_iters: 0,
            failure_persistence: None,
            ..Config::default()
        };
        let mut runner = TestRunner::new_with_rng(config, self.rng());
        let ran = Cell::new(0u32);
        let found: RefCell<Option<(String, Obs, Obs)>> = RefCell::new(None);
        let too_many_hung = Cell::new(false);
        let result = runner.run(&strategy, |input| {
            ran.set(ran.get() + 1);
            let shown = format!("{input:?}");
            self.mark("orig", &shown);
            let o = orig(&input);
            self.mark("rebuild", &shown);
            let r = rebuild(&input);
            if self.hung.get() > MAX_HUNG {
                too_many_hung.set(true);
                return Err(TestCaseError::fail("too many hung calls"));
            }
            if o.agrees(&r) {
                Ok(())
            } else {
                *found.borrow_mut() = Some((shown, o, r));
                Err(TestCaseError::fail("diverged"))
            }
        });
        let head = format!("{{\"cases\":{},\"hung\":{}", ran.get(), self.hung.get());
        let found = found.into_inner();
        match (result, found) {
            _ if too_many_hung.get() => format!(
                "{head},\"outcome\":\"aborted\",\"reason\":{}}}",
                json_string(&format!("more than {MAX_HUNG} calls did not return"))
            ),
            (Ok(()), _) => format!("{head},\"outcome\":\"agree\"}}"),
            (Err(TestError::Fail(..)), Some((input, o, r))) => format!(
                "{head},\"outcome\":\"diverge\",\"input\":{},\"original\":{},\"rebuilt\":{}}}",
                json_string(&input),
                o.json(),
                r.json()
            ),
            (Err(TestError::Fail(reason, _)), None) | (Err(TestError::Abort(reason)), _) => {
                format!(
                    "{head},\"outcome\":\"aborted\",\"reason\":{}}}",
                    json_string(&reason.to_string())
                )
            }
        }
    }
}

/// A target's entry point: runs it against the rebuild named, or `None` if there is no such
/// rebuild.
pub type Target = fn(&str, &Run) -> Option<String>;

/// The harness's `main`.
pub fn main(targets: &[Target]) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = "usage: molde-harness <target> <rebuild> <cases> <seed> <timeout ms> <progress>";
    let [target, rebuild, cases, seed, timeout, progress] = args.as_slice() else {
        eprintln!("{usage}");
        std::process::exit(2);
    };
    let parsed = (
        target.parse::<usize>(),
        cases.parse::<u32>(),
        seed.parse::<u64>(),
        timeout.parse::<u64>(),
    );
    let (Ok(target), Ok(cases), Ok(seed), Ok(timeout)) = parsed else {
        eprintln!("{usage}");
        std::process::exit(2);
    };
    let Some(entry) = targets.get(target) else {
        eprintln!("molde-harness: no target {target}");
        std::process::exit(2);
    };
    // Panics are observations: keep them off stderr.
    std::panic::set_hook(Box::new(|_| {}));
    let run = Run::new(
        cases,
        seed,
        Duration::from_millis(timeout),
        PathBuf::from(progress),
    );
    let _ = std::fs::write(&run.progress, "");
    match entry(rebuild, &run) {
        Some(line) => println!("{line}"),
        None => {
            eprintln!("molde-harness: no rebuild {rebuild}");
            std::process::exit(2);
        }
    }
}
