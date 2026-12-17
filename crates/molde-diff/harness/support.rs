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
//! [`Observe`]), panicked, or did not finish in time. When they differ, proptest shrinks the
//! input to a minimal one, the divergence is printed as a JSON line, and the search goes on
//! with a new seed until the pair's cases are spent (ADR-002). Before each call, the side and
//! the input are written to the progress file, so that if the process dies (a stack overflow,
//! an abort), molde knows which call killed it. The last line on stdout sums up the pair.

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
/// Most distinct divergences reported per pair.
const MAX_DIVERGENCES: usize = 8;
/// Most searches per pair: each one ends at a divergence.
const MAX_ROUNDS: u32 = 32;
/// Most shrinking steps per divergence.
const MAX_SHRINK_ITERS: u32 = 1024;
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

/// Writes a value as JSON, following serde's conventions where JSON allows: `()` and `None` are
/// `null`, `Some(v)` is `v`, `Ok(v)` is `{"Ok": v}`, tuples and arrays are arrays. Maps are
/// arrays of `[key, value]` pairs, since keys need not be strings; hash maps and sets are sorted
/// by their text. Floats that JSON cannot hold are strings: `"NaN"`, `"inf"`, `"-inf"`.
pub trait Json {
    fn json(&self, out: &mut String);
}

/// The JSON text of a value.
pub fn to_json<T: Json + ?Sized>(value: &T) -> String {
    let mut out = String::new();
    value.json(&mut out);
    out
}

thread_local! {
    static SERDE_MODE: Cell<bool> = const { Cell::new(false) };
}

/// Whether [`Json`] is writing the form serde's derives read ([`serde_text`]).
pub fn serde_mode() -> bool {
    SERDE_MODE.with(Cell::get)
}

/// A value as serde's derives read it from JSON, to build the crate's types that the harness
/// cannot build field by field: as [`Json`] writes it, except that maps are objects with their
/// keys as strings, and fields and variants have the names serde gives them.
pub fn serde_text<T: Json + ?Sized>(value: &T) -> String {
    let before = SERDE_MODE.with(|mode| mode.replace(true));
    let text = to_json(value);
    SERDE_MODE.with(|mode| mode.set(before));
    text
}

/// A map's entries: `[[k, v], ...]`, or `{"k": v, ...}` in [`serde_mode`]. Sorted by their text
/// when `sort` (hash maps).
fn json_map<'a, K: Json + 'a, V: Json + 'a>(
    entries: impl Iterator<Item = (&'a K, &'a V)>,
    sort: bool,
    out: &mut String,
) {
    let serde = serde_mode();
    let mut items: Vec<String> = entries
        .map(|(k, v)| {
            if serde {
                // serde_json reads numbers and booleans as keys from strings.
                let key = to_json(k);
                let key = if key.starts_with('"') {
                    key
                } else {
                    json_string(&key)
                };
                format!("{key}:{}", to_json(v))
            } else {
                format!("[{},{}]", to_json(k), to_json(v))
            }
        })
        .collect();
    if sort {
        items.sort();
    }
    if serde {
        out.push('{');
        out.push_str(&items.join(","));
        out.push('}');
    } else {
        json_array(items, out);
    }
}

/// A map that holds the crate's types, which mirrors keep as a vector of pairs: written as a
/// map.
pub struct AsMap<'a, K, V>(pub &'a [(K, V)]);

impl<K: Json, V: Json> Json for AsMap<'_, K, V> {
    fn json(&self, out: &mut String) {
        json_map(self.0.iter().map(|(k, v)| (k, v)), false, out);
    }
}

macro_rules! json_number {
    ($($t:ty),*) => {$(
        impl Json for $t {
            fn json(&self, out: &mut String) {
                let _ = write!(out, "{self}");
            }
        }
    )*};
}

json_number!(
    i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, bool
);

macro_rules! json_float {
    ($($t:ty),*) => {$(
        impl Json for $t {
            fn json(&self, out: &mut String) {
                if self.is_nan() {
                    out.push_str("\"NaN\"");
                } else if self.is_infinite() {
                    out.push_str(if *self > 0.0 { "\"inf\"" } else { "\"-inf\"" });
                } else {
                    let _ = write!(out, "{self:?}");
                }
            }
        }
    )*};
}

json_float!(f32, f64);

impl Json for char {
    fn json(&self, out: &mut String) {
        out.push_str(&json_string(&self.to_string()));
    }
}

impl Json for str {
    fn json(&self, out: &mut String) {
        out.push_str(&json_string(self));
    }
}

impl Json for String {
    fn json(&self, out: &mut String) {
        out.push_str(&json_string(self));
    }
}

impl Json for () {
    fn json(&self, out: &mut String) {
        out.push_str("null");
    }
}

impl<T: Json + ?Sized> Json for &T {
    fn json(&self, out: &mut String) {
        (**self).json(out);
    }
}

fn json_array(items: impl IntoIterator<Item = String>, out: &mut String) {
    out.push('[');
    out.push_str(&items.into_iter().collect::<Vec<_>>().join(","));
    out.push(']');
}

impl<T: Json> Json for [T] {
    fn json(&self, out: &mut String) {
        json_array(self.iter().map(|v| to_json(v)), out);
    }
}

impl<T: Json, const N: usize> Json for [T; N] {
    fn json(&self, out: &mut String) {
        json_array(self.iter().map(|v| to_json(v)), out);
    }
}

impl<T: Json> Json for Vec<T> {
    fn json(&self, out: &mut String) {
        json_array(self.iter().map(|v| to_json(v)), out);
    }
}

impl<T: Json> Json for Option<T> {
    fn json(&self, out: &mut String) {
        match self {
            None => out.push_str("null"),
            Some(v) => v.json(out),
        }
    }
}

impl<T: Json, E: Json> Json for Result<T, E> {
    fn json(&self, out: &mut String) {
        match self {
            Ok(v) => {
                out.push_str("{\"Ok\":");
                v.json(out);
            }
            Err(e) => {
                out.push_str("{\"Err\":");
                e.json(out);
            }
        }
        out.push('}');
    }
}

impl<K: Json, V: Json, S> Json for HashMap<K, V, S> {
    fn json(&self, out: &mut String) {
        json_map(self.iter(), true, out);
    }
}

impl<K: Json, V: Json> Json for BTreeMap<K, V> {
    fn json(&self, out: &mut String) {
        json_map(self.iter(), false, out);
    }
}

impl<T: Json, S> Json for HashSet<T, S> {
    fn json(&self, out: &mut String) {
        let mut items: Vec<String> = self.iter().map(|v| to_json(v)).collect();
        items.sort();
        json_array(items, out);
    }
}

impl<T: Json> Json for BTreeSet<T> {
    fn json(&self, out: &mut String) {
        json_array(self.iter().map(|v| to_json(v)), out);
    }
}

macro_rules! json_tuple {
    ($($name:ident)+) => {
        impl<$($name: Json),+> Json for ($($name,)+) {
            #[allow(non_snake_case)]
            fn json(&self, out: &mut String) {
                let ($($name,)+) = self;
                json_array([$(to_json($name)),+], out);
            }
        }
    };
}

json_tuple!(A);
json_tuple!(A B);
json_tuple!(A B C);
json_tuple!(A B C D);
json_tuple!(A B C D E);
json_tuple!(A B C D E F);
json_tuple!(A B C D E F G);
json_tuple!(A B C D E F G H);
json_tuple!(A B C D E F G H I);
json_tuple!(A B C D E F G H I J);
json_tuple!(A B C D E F G H I J K);
json_tuple!(A B C D E F G H I J K L);

/// How a struct or an enum variant holds its fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Unit,
    Tuple,
    Named,
}

/// Renders a struct or a variant of the crate as `derive(Debug)` does: `Name`, `Name(a, b)` or
/// `Name { x: a, y: b }`, the fields by [`Observe`].
pub fn observe_fields(out: &mut String, name: &str, style: Style, fields: &[(&str, &dyn Observe)]) {
    out.push_str(name);
    if fields.is_empty() {
        return;
    }
    let named = style == Style::Named;
    out.push_str(if named { " { " } else { "(" });
    for (i, (field, value)) in fields.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        if named {
            out.push_str(field);
            out.push_str(": ");
        }
        value.observe(out);
    }
    out.push_str(if named { " }" } else { ")" });
}

/// Writes a struct (`variant` is `None`) or a variant of the crate as JSON, as serde's derives
/// do by default: a unit struct is `null`, a newtype its field, a tuple an array, named fields
/// an object; a unit variant is its name, any other `{"Name": fields}`.
pub fn json_fields(
    out: &mut String,
    variant: Option<&str>,
    style: Style,
    fields: &[(&str, &dyn Json)],
) {
    let payload = |out: &mut String| match style {
        Style::Unit => out.push_str("null"),
        Style::Tuple if fields.len() == 1 => fields[0].1.json(out),
        Style::Tuple => json_array(fields.iter().map(|(_, v)| to_json(*v)), out),
        Style::Named => {
            out.push('{');
            for (i, (field, value)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&json_string(field));
                out.push(':');
                value.json(out);
            }
            out.push('}');
        }
    };
    match variant {
        None => payload(out),
        Some(name) if style == Style::Unit => out.push_str(&json_string(name)),
        Some(name) => {
            out.push('{');
            out.push_str(&json_string(name));
            out.push(':');
            payload(out);
            out.push('}');
        }
    }
}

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
/// a mix of both, and sometimes [`tokens`].
pub fn string(max: usize) -> BoxedStrategy<String> {
    let ascii = proptest::char::range(' ', '~');
    let unicode = any::<char>();
    let mixed = prop_oneof![
        3 => proptest::char::range(' ', '~'),
        1 => any::<char>(),
    ];
    let chars = prop_oneof![
        3 => proptest::collection::vec(ascii, 0..=max).prop_map(String::from_iter),
        1 => proptest::collection::vec(unicode, 0..=max).prop_map(String::from_iter),
        1 => proptest::collection::vec(mixed, 0..=max).prop_map(String::from_iter),
        2 => tokens(max),
    ];
    chars.boxed()
}

/// Strings made of tokens, as parsers read them: runs of digits (up to 24, more than a `u64`
/// holds), lowercase and uppercase letters, punctuation and spaces. Random characters almost
/// never put 20 digits in a row, or a long number before a letter.
pub fn tokens(max: usize) -> BoxedStrategy<String> {
    let token = prop_oneof![
        3 => proptest::collection::vec(proptest::char::range('0', '9'), 1..=24)
            .prop_map(String::from_iter),
        2 => proptest::char::range('a', 'z').prop_map(String::from),
        1 => proptest::char::range('A', 'Z').prop_map(String::from),
        1 => proptest::sample::select(vec![' ', '.', ',', '-', '+', ':', '_', '/', '@', '#'])
            .prop_map(String::from),
    ];
    proptest::collection::vec(token, 0..=8)
        .prop_map(move |tokens| tokens.concat().chars().take(max).collect())
        .boxed()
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
    /// Cases run so far, shrinking steps left out.
    ran: Cell<u32>,
    hung: Cell<u32>,
    /// The divergence lines printed so far.
    found: RefCell<Vec<String>>,
}

impl Run {
    pub fn new(cases: u32, seed: u64, timeout: Duration, progress: PathBuf) -> Self {
        Self {
            cases,
            seed,
            timeout,
            progress,
            ran: Cell::new(0),
            hung: Cell::new(0),
            found: RefCell::new(Vec::new()),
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

    /// The divergence lines printed so far.
    pub fn divergences(&self) -> Vec<String> {
        self.found.borrow().clone()
    }

    /// Notes the call about to be made, for molde to read if the process dies during it: the
    /// side, the counts so far, the input (`Debug`, then JSON) and, before the rebuild's call,
    /// what the original did.
    fn mark(&self, side: &str, shown: &str, json: &str, original: Option<&Obs>) {
        let original = original.map(Obs::json).unwrap_or_default();
        let _ = std::fs::write(
            &self.progress,
            format!(
                "{side}\n{} {}\n{shown}\n{json}\n{original}",
                self.ran.get(),
                self.hung.get()
            ),
        );
    }

    /// Calls both sides on `input`.
    fn both<V: Debug + Json>(
        &self,
        input: &V,
        orig: &impl Fn(&V) -> Obs,
        rebuild: &impl Fn(&V) -> Obs,
    ) -> (Obs, Obs) {
        let shown = format!("{input:?}");
        let json = to_json(input);
        self.mark("orig", &shown, &json, None);
        let o = orig(input);
        self.mark("rebuild", &shown, &json, Some(&o));
        let r = rebuild(input);
        (o, r)
    }

    /// The generator of search `round`: the pair's seed and the round, spread over the 32
    /// bytes ChaCha takes (SplitMix64).
    fn rng(&self, round: u32) -> TestRng {
        let mut state = self.seed ^ u64::from(round).wrapping_mul(0xD1B5_4A32_D192_ED03);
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

    /// Compares the original and a rebuild on up to `cases` inputs from `strategy`. Prints each
    /// distinct minimal divergence as it is found, and returns the summary line.
    ///
    /// Each search runs until a divergence or the end of the cases left; proptest then shrinks
    /// the input, and the minimal input is run again on both sides, so its observations are
    /// its own. A divergence where a call timed out is not shrunk, and ends the search: every
    /// further attempt could hang another thread.
    pub fn pair<S>(
        &self,
        strategy: S,
        orig: impl Fn(&S::Value) -> Obs,
        rebuild: impl Fn(&S::Value) -> Obs,
    ) -> String
    where
        S: Strategy,
        S::Value: Debug + Json,
    {
        let mut left = self.cases;
        let mut seen: HashSet<String> = HashSet::new();
        let mut stopped: Option<String> = None;
        let mut round = 0;
        while left > 0 && seen.len() < MAX_DIVERGENCES && round < MAX_ROUNDS {
            let config = Config {
                cases: left,
                max_shrink_iters: MAX_SHRINK_ITERS,
                failure_persistence: None,
                ..Config::default()
            };
            let mut runner = TestRunner::new_with_rng(config, self.rng(round));
            let cases = Cell::new(0u32);
            let failed = Cell::new(false);
            let unshrinkable: RefCell<Option<(String, String, Obs, Obs)>> = RefCell::new(None);
            let hung_out = Cell::new(false);
            let result = runner.run(&strategy, |input| {
                // Shrinking a timeout, or going on after too many hung calls: let it end.
                if unshrinkable.borrow().is_some() || hung_out.get() {
                    return Ok(());
                }
                if !failed.get() {
                    cases.set(cases.get() + 1);
                    self.ran.set(self.ran.get() + 1);
                }
                let (o, r) = self.both(&input, &orig, &rebuild);
                if self.hung.get() > MAX_HUNG {
                    hung_out.set(true);
                    return Err(TestCaseError::fail("too many hung calls"));
                }
                let timed_out = o == Obs::Timeout || r == Obs::Timeout;
                // While shrinking, an input that hangs is not a simpler case of the divergence.
                if o.agrees(&r) || (failed.get() && timed_out) {
                    return Ok(());
                }
                if !failed.get() {
                    failed.set(true);
                    if timed_out {
                        *unshrinkable.borrow_mut() =
                            Some((format!("{input:?}"), to_json(&input), o, r));
                    }
                }
                Err(TestCaseError::fail("diverged"))
            });
            left = left.saturating_sub(cases.get().max(1));
            if hung_out.get() {
                stopped = Some(format!("more than {MAX_HUNG} calls did not return"));
                break;
            }
            let minimal = match result {
                Ok(()) => break,
                Err(TestError::Abort(reason)) => {
                    let reason = reason.to_string();
                    // The only filters keep what the original's `Deserialize` accepts.
                    stopped = Some(if reason.contains("local rejects") {
                        "the original's `Deserialize` refused almost every generated value of a \
                         type built through serde (serde attributes the mirror does not follow?)"
                            .to_owned()
                    } else {
                        reason
                    });
                    break;
                }
                Err(TestError::Fail(_, minimal)) => minimal,
            };
            let unshrunk = unshrinkable.into_inner();
            let timed_out = unshrunk.is_some();
            let (shown, json, o, r, shrunk) = match unshrunk {
                Some((shown, json, o, r)) => (shown, json, o, r, false),
                None => {
                    let (o, r) = self.both(&minimal, &orig, &rebuild);
                    (format!("{minimal:?}"), to_json(&minimal), o, r, true)
                }
            };
            // A minimal input that agrees when run again is nondeterminism, for calibration.
            if !o.agrees(&r) && seen.insert(shown.clone()) {
                let line = format!(
                    "{{\"divergence\":{{\"input\":{},\"input_json\":{json},\"original\":{},\
                     \"rebuilt\":{},\"shrunk\":{shrunk}}}}}",
                    json_string(&shown),
                    o.json(),
                    r.json()
                );
                // Printed now, so that it outlives a crash later in the pair.
                println!("{line}");
                self.found.borrow_mut().push(line);
            }
            // Each further hang would leave another thread behind.
            if timed_out {
                break;
            }
            round += 1;
        }
        let head = format!(
            "{{\"cases\":{},\"hung\":{}",
            self.ran.get(),
            self.hung.get()
        );
        match stopped {
            None => format!("{head},\"end\":\"completed\"}}"),
            Some(reason) => format!(
                "{head},\"end\":\"aborted\",\"reason\":{}}}",
                json_string(&reason)
            ),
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
