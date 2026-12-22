//! Support code for the harness crates molde generates (SPEC.md §5.4). Copied verbatim into each
//! one as `src/support.rs`; molde-diff also compiles it in its own tests.
//!
//! A harness binary runs one (function, rebuild) pair per invocation:
//!
//! ```text
//! molde-harness <target index> <rebuild> <cases> <seed> <timeout ms> <progress file>
//! ```
//!
//! or evaluates inputs found by such runs on the original and every rebuild
//! ([`Run::evaluate`]):
//!
//! ```text
//! molde-harness evaluate <target index> <timeout ms> <progress file> <inputs file> <first> [<skipped>]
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
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestError, TestRng, TestRunner};

/// Hung calls tolerated in one run. Each leaves a thread behind, which may keep a core busy.
const MAX_HUNG: u32 = 4;
/// Most distinct divergences reported per pair, unless the command line asks for fewer.
const MAX_DIVERGENCES: usize = 8;
/// Most searches per pair: each one ends at a divergence.
const MAX_ROUNDS: u32 = 32;
/// Most shrinking steps per divergence.
const MAX_SHRINK_ITERS: u32 = 1024;
/// Stack size of the threads that run calls.
const STACK: usize = 16 * 1024 * 1024;

/// What a call returned, as a tree: compared as its canonical text ([`Ov::text`]), or
/// structurally under a function's normalizers ([`Norm`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Ov {
    /// Compared by its text: integers, booleans, characters, strings (`Debug`), `()`.
    Text(String),
    /// A float, with its `Debug` text, which tells `-0.0` from `0.0`. `single`: an `f32`.
    Float {
        value: f64,
        single: bool,
        text: String,
    },
    /// `[a, b]`: slices, vectors, arrays.
    List(Vec<Ov>),
    /// `(a, b)`, `(a,)`.
    Tuple(Vec<Ov>),
    /// `{a, b}`: sets, hash sets sorted by their items' text.
    Set(Vec<Ov>),
    /// `{k: v}`: maps, hash maps sorted by their entries' text.
    Map(Vec<(Ov, Ov)>),
    /// `None`, `Some(v)`.
    Option(Option<Box<Ov>>),
    /// `Ok(v)`, `Err(e)`.
    Result { ok: bool, value: Box<Ov> },
    /// A struct or an enum variant of the crate, as `derive(Debug)` shows it: `Name`,
    /// `Name(a, b)`, `Name { x: a }`.
    Node {
        name: String,
        variant: bool,
        style: Style,
        fields: Vec<(String, Ov)>,
    },
    /// A value of a type observed through serde: its canonical JSON, and the name of its enum
    /// variant when it is one.
    Json {
        text: String,
        variant: Option<String>,
    },
}

impl Ov {
    /// The canonical text: equal values give equal text, whatever their hashing order.
    pub fn text(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        let items = |out: &mut String, items: &[Ov]| {
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                item.write(out);
            }
        };
        match self {
            Ov::Text(text) | Ov::Float { text, .. } | Ov::Json { text, .. } => out.push_str(text),
            Ov::List(list) => {
                out.push('[');
                items(out, list);
                out.push(']');
            }
            Ov::Tuple(list) => {
                out.push('(');
                items(out, list);
                if list.len() == 1 {
                    out.push(',');
                }
                out.push(')');
            }
            Ov::Set(list) => {
                out.push('{');
                items(out, list);
                out.push('}');
            }
            Ov::Map(entries) => {
                out.push('{');
                for (i, (k, v)) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    k.write(out);
                    out.push_str(": ");
                    v.write(out);
                }
                out.push('}');
            }
            Ov::Option(None) => out.push_str("None"),
            Ov::Option(Some(v)) => {
                out.push_str("Some(");
                v.write(out);
                out.push(')');
            }
            Ov::Result { ok, value } => {
                out.push_str(if *ok { "Ok(" } else { "Err(" });
                value.write(out);
                out.push(')');
            }
            Ov::Node {
                name,
                style,
                fields,
                ..
            } => {
                out.push_str(name);
                if fields.is_empty() {
                    return;
                }
                let named = *style == Style::Named;
                out.push_str(if named { " { " } else { "(" });
                for (i, (field, value)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    if named {
                        out.push_str(field);
                        out.push_str(": ");
                    }
                    value.write(out);
                }
                out.push_str(if named { " }" } else { ")" });
            }
        }
    }

    /// The enum variant this value is, for `err_variant_only`.
    fn variant(&self) -> Option<&str> {
        match self {
            Ov::Node {
                name,
                variant: true,
                ..
            } => Some(name),
            Ov::Json { variant, .. } => variant.as_deref(),
            _ => None,
        }
    }
}

/// How to compare one function's results (SPEC.md §5.4.3, `[diff.normalize]`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Norm {
    /// Floats agree when at most this many ULPs apart (in their own width).
    pub float_ulps: Option<u32>,
    /// Floats agree when at most this far apart.
    pub float_epsilon: Option<f64>,
    /// Lists agree when they hold the same items in any order.
    pub unordered: bool,
    /// Two `Err`s agree when they are the same variant, whatever it holds. An error that is
    /// not an enum agrees with any other such error.
    pub err_variant_only: bool,
    /// Two panics agree only with the same message.
    pub compare_panic_messages: bool,
}

impl Norm {
    /// No normalizer touches values: they agree when their text is equal.
    fn exact_values(&self) -> bool {
        self.float_ulps.is_none()
            && self.float_epsilon.is_none()
            && !self.unordered
            && !self.err_variant_only
    }

    /// Whether `a` and `b` agree.
    pub fn same(&self, a: &Ov, b: &Ov) -> bool {
        if self.exact_values() {
            return a.text() == b.text();
        }
        self.same_tree(a, b)
    }

    fn same_tree(&self, a: &Ov, b: &Ov) -> bool {
        let pairwise = |x: &[Ov], y: &[Ov]| {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| self.same_tree(a, b))
        };
        match (a, b) {
            (Ov::Text(x), Ov::Text(y)) | (Ov::Json { text: x, .. }, Ov::Json { text: y, .. }) => {
                x == y
            }
            (
                Ov::Float {
                    value: x,
                    single,
                    text: tx,
                },
                Ov::Float {
                    value: y, text: ty, ..
                },
            ) => self.floats(*x, *y, *single) || tx == ty,
            (Ov::List(x), Ov::List(y)) if self.unordered => self.multiset(x, y),
            (Ov::List(x), Ov::List(y)) | (Ov::Tuple(x), Ov::Tuple(y)) => pairwise(x, y),
            // Sorted by text, which a float tolerance can reorder: matched in any order.
            (Ov::Set(x), Ov::Set(y)) => self.multiset(x, y),
            (Ov::Map(x), Ov::Map(y)) => {
                let entry = |(k, v): &(Ov, Ov)| Ov::Tuple(vec![k.clone(), v.clone()]);
                let x: Vec<Ov> = x.iter().map(entry).collect();
                let y: Vec<Ov> = y.iter().map(entry).collect();
                self.multiset(&x, &y)
            }
            (Ov::Option(None), Ov::Option(None)) => true,
            (Ov::Option(Some(x)), Ov::Option(Some(y))) => self.same_tree(x, y),
            (
                Ov::Result {
                    ok: false,
                    value: x,
                },
                Ov::Result {
                    ok: false,
                    value: y,
                },
            ) if self.err_variant_only => x.variant() == y.variant(),
            (Ov::Result { ok: a, value: x }, Ov::Result { ok: b, value: y }) => {
                a == b && self.same_tree(x, y)
            }
            (
                Ov::Node {
                    name: n1,
                    style: s1,
                    fields: f1,
                    ..
                },
                Ov::Node {
                    name: n2,
                    style: s2,
                    fields: f2,
                    ..
                },
            ) => {
                n1 == n2
                    && s1 == s2
                    && f1.len() == f2.len()
                    && f1
                        .iter()
                        .zip(f2)
                        .all(|((a, x), (b, y))| a == b && self.same_tree(x, y))
            }
            _ => false,
        }
    }

    /// Floats under `float_ulps` or `float_epsilon`: every NaN agrees with every other, `-0.0`
    /// with `0.0`, and an infinity only with itself (not with the largest finite float, one ULP
    /// away). Without either, only their text decides.
    fn floats(&self, x: f64, y: f64, single: bool) -> bool {
        if self.float_ulps.is_none() && self.float_epsilon.is_none() {
            return false;
        }
        if x.is_nan() || y.is_nan() {
            return x.is_nan() && y.is_nan();
        }
        if x == y {
            return true;
        }
        if x.is_infinite() || y.is_infinite() {
            return false;
        }
        if let Some(epsilon) = self.float_epsilon {
            return (x - y).abs() <= epsilon;
        }
        let ulps = self.float_ulps.unwrap_or(0);
        ulp_distance(x, y, single) <= u64::from(ulps)
    }

    /// Whether `x` and `y` hold agreeing items, each matched once, in any order.
    fn multiset(&self, x: &[Ov], y: &[Ov]) -> bool {
        if x.len() != y.len() {
            return false;
        }
        let mut used = vec![false; y.len()];
        x.iter().all(|a| {
            let found = y
                .iter()
                .enumerate()
                .find(|(i, b)| !used[*i] && self.same_tree(a, b));
            match found {
                Some((i, _)) => {
                    used[i] = true;
                    true
                }
                None => false,
            }
        })
    }
}

/// How many representable floats lie between `x` and `y`, in `f32` when `single`.
fn ulp_distance(x: f64, y: f64, single: bool) -> u64 {
    // The bits as integers in the floats' order, with `-0.0` and `0.0` both at 0.
    let (a, b) = if single {
        let ordered = |v: f64| {
            let bits = i64::from((v as f32).to_bits() as i32);
            if bits < 0 {
                i64::from(i32::MIN) - bits
            } else {
                bits
            }
        };
        (i128::from(ordered(x)), i128::from(ordered(y)))
    } else {
        let ordered = |v: f64| {
            let bits = v.to_bits() as i64;
            if bits < 0 { i64::MIN - bits } else { bits }
        };
        (i128::from(ordered(x)), i128::from(ordered(y)))
    };
    u64::try_from((a - b).unsigned_abs()).unwrap_or(u64::MAX)
}

/// Observes a value as an [`Ov`].
pub trait Observe {
    fn observe(&self) -> Ov;
}

/// The canonical text of a value.
pub fn observe<T: Observe + ?Sized>(value: &T) -> String {
    value.observe().text()
}

macro_rules! by_debug {
    ($($t:ty),*) => {$(
        impl Observe for $t {
            fn observe(&self) -> Ov {
                Ov::Text(format!("{self:?}"))
            }
        }
    )*};
}

by_debug!(
    bool, char, i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, str, String
);

// By `Debug` too: every NaN prints `NaN`, and `-0.0` stays apart from `0.0`.
impl Observe for f32 {
    fn observe(&self) -> Ov {
        Ov::Float {
            value: f64::from(*self),
            single: true,
            text: format!("{self:?}"),
        }
    }
}

impl Observe for f64 {
    fn observe(&self) -> Ov {
        Ov::Float {
            value: *self,
            single: false,
            text: format!("{self:?}"),
        }
    }
}

impl Observe for () {
    fn observe(&self) -> Ov {
        Ov::Text("()".to_owned())
    }
}

impl<T: Observe + ?Sized> Observe for &T {
    fn observe(&self) -> Ov {
        (**self).observe()
    }
}

/// Items of a collection without an order, sorted by their text.
fn sorted(mut items: Vec<Ov>) -> Vec<Ov> {
    items.sort_by_cached_key(Ov::text);
    items
}

impl<T: Observe> Observe for [T] {
    fn observe(&self) -> Ov {
        Ov::List(self.iter().map(Observe::observe).collect())
    }
}

impl<T: Observe, const N: usize> Observe for [T; N] {
    fn observe(&self) -> Ov {
        Ov::List(self.iter().map(Observe::observe).collect())
    }
}

impl<T: Observe> Observe for Vec<T> {
    fn observe(&self) -> Ov {
        Ov::List(self.iter().map(Observe::observe).collect())
    }
}

impl<T: Observe> Observe for Option<T> {
    fn observe(&self) -> Ov {
        Ov::Option(self.as_ref().map(|v| Box::new(v.observe())))
    }
}

impl<T: Observe, E: Observe> Observe for Result<T, E> {
    fn observe(&self) -> Ov {
        match self {
            Ok(v) => Ov::Result {
                ok: true,
                value: Box::new(v.observe()),
            },
            Err(e) => Ov::Result {
                ok: false,
                value: Box::new(e.observe()),
            },
        }
    }
}

impl<K: Observe, V: Observe, S> Observe for HashMap<K, V, S> {
    fn observe(&self) -> Ov {
        let mut entries: Vec<(String, (Ov, Ov))> = self
            .iter()
            .map(|(k, v)| {
                let entry = (k.observe(), v.observe());
                (format!("{}: {}", entry.0.text(), entry.1.text()), entry)
            })
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Ov::Map(entries.into_iter().map(|(_, e)| e).collect())
    }
}

impl<T: Observe, S> Observe for HashSet<T, S> {
    fn observe(&self) -> Ov {
        Ov::Set(sorted(self.iter().map(Observe::observe).collect()))
    }
}

impl<K: Observe, V: Observe> Observe for BTreeMap<K, V> {
    fn observe(&self) -> Ov {
        Ov::Map(
            self.iter()
                .map(|(k, v)| (k.observe(), v.observe()))
                .collect(),
        )
    }
}

impl<T: Observe> Observe for BTreeSet<T> {
    fn observe(&self) -> Ov {
        Ov::Set(self.iter().map(Observe::observe).collect())
    }
}

macro_rules! tuple {
    ($($name:ident)+) => {
        impl<$($name: Observe),+> Observe for ($($name,)+) {
            #[allow(non_snake_case)]
            fn observe(&self) -> Ov {
                let ($($name,)+) = self;
                Ov::Tuple(vec![$($name.observe()),+])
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

/// The words of a saved input ([`Replay`]).
pub type Words<'a> = std::str::SplitAsciiWhitespace<'a>;

/// Saves a generated input as text and reads the same value back, to call other rebuilds on it
/// later. [`Json`] is for people and loses some values (a NaN's sign, `Some(None)`); this loses
/// none. Words separated by spaces, on one line: integers in decimal, floats as their bits,
/// characters as their code points, a length before the items of anything that has one.
pub trait Replay: Sized {
    fn save(&self, out: &mut String);
    fn load(words: &mut Words<'_>) -> Option<Self>;
}

/// The saved form of an input.
pub fn save<T: Replay>(value: &T) -> String {
    let mut out = String::new();
    value.save(&mut out);
    out.truncate(out.trim_end().len());
    out
}

/// The input that `text` saves, or `None` if it is not the saved form of a `T`.
pub fn load<T: Replay>(text: &str) -> Option<T> {
    let mut words = text.split_ascii_whitespace();
    let value = T::load(&mut words)?;
    words.next().is_none().then_some(value)
}

/// Saves a length or the index of an enum variant.
pub fn save_index(n: usize, out: &mut String) {
    let _ = write!(out, "{n} ");
}

/// Reads what [`save_index`] wrote.
pub fn load_index(words: &mut Words<'_>) -> Option<usize> {
    words.next()?.parse().ok()
}

macro_rules! replay_by_text {
    ($($t:ty),*) => {$(
        impl Replay for $t {
            fn save(&self, out: &mut String) {
                let _ = write!(out, "{self} ");
            }
            fn load(words: &mut Words<'_>) -> Option<Self> {
                words.next()?.parse().ok()
            }
        }
    )*};
}

replay_by_text!(
    bool, i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize
);

macro_rules! replay_by_bits {
    ($($t:ty),*) => {$(
        impl Replay for $t {
            fn save(&self, out: &mut String) {
                let _ = write!(out, "{} ", self.to_bits());
            }
            fn load(words: &mut Words<'_>) -> Option<Self> {
                Some(<$t>::from_bits(words.next()?.parse().ok()?))
            }
        }
    )*};
}

replay_by_bits!(f32, f64);

impl Replay for char {
    fn save(&self, out: &mut String) {
        u32::from(*self).save(out);
    }
    fn load(words: &mut Words<'_>) -> Option<Self> {
        char::from_u32(u32::load(words)?)
    }
}

impl Replay for () {
    fn save(&self, _: &mut String) {}
    fn load(_: &mut Words<'_>) -> Option<Self> {
        Some(())
    }
}

impl Replay for String {
    fn save(&self, out: &mut String) {
        save_index(self.chars().count(), out);
        self.chars().for_each(|c| c.save(out));
    }
    fn load(words: &mut Words<'_>) -> Option<Self> {
        (0..load_index(words)?).map(|_| char::load(words)).collect()
    }
}

impl<T: Replay> Replay for Vec<T> {
    fn save(&self, out: &mut String) {
        save_index(self.len(), out);
        self.iter().for_each(|v| v.save(out));
    }
    fn load(words: &mut Words<'_>) -> Option<Self> {
        (0..load_index(words)?).map(|_| T::load(words)).collect()
    }
}

impl<T: Replay, const N: usize> Replay for [T; N] {
    fn save(&self, out: &mut String) {
        self.iter().for_each(|v| v.save(out));
    }
    fn load(words: &mut Words<'_>) -> Option<Self> {
        let items: Option<Vec<T>> = (0..N).map(|_| T::load(words)).collect();
        items?.try_into().ok()
    }
}

impl<T: Replay> Replay for Option<T> {
    fn save(&self, out: &mut String) {
        save_index(usize::from(self.is_some()), out);
        if let Some(v) = self {
            v.save(out);
        }
    }
    fn load(words: &mut Words<'_>) -> Option<Self> {
        match load_index(words)? {
            0 => Some(None),
            1 => Some(Some(T::load(words)?)),
            _ => None,
        }
    }
}

impl<T: Replay, E: Replay> Replay for Result<T, E> {
    fn save(&self, out: &mut String) {
        save_index(usize::from(self.is_ok()), out);
        match self {
            Ok(v) => v.save(out),
            Err(e) => e.save(out),
        }
    }
    fn load(words: &mut Words<'_>) -> Option<Self> {
        match load_index(words)? {
            0 => Some(Err(E::load(words)?)),
            1 => Some(Ok(T::load(words)?)),
            _ => None,
        }
    }
}

/// Saves the items of a collection without an order, sorted by their text, so that equal
/// collections are saved alike.
fn save_sorted(mut items: Vec<String>, out: &mut String) {
    items.sort();
    save_index(items.len(), out);
    items.iter().for_each(|item| out.push_str(item));
}

fn saved<T: Replay>(value: &T) -> String {
    let mut out = String::new();
    value.save(&mut out);
    out
}

macro_rules! replay_map {
    ($($map:ident: $($bound:ident)+;)*) => {$(
        impl<K: Replay $(+ $bound)+, V: Replay> Replay for $map<K, V> {
            fn save(&self, out: &mut String) {
                let entries = self.iter().map(|(k, v)| saved(k) + &saved(v)).collect();
                save_sorted(entries, out);
            }
            fn load(words: &mut Words<'_>) -> Option<Self> {
                (0..load_index(words)?)
                    .map(|_| Some((K::load(words)?, V::load(words)?)))
                    .collect()
            }
        }
    )*};
}

macro_rules! replay_set {
    ($($set:ident: $($bound:ident)+;)*) => {$(
        impl<T: Replay $(+ $bound)+> Replay for $set<T> {
            fn save(&self, out: &mut String) {
                save_sorted(self.iter().map(saved).collect(), out);
            }
            fn load(words: &mut Words<'_>) -> Option<Self> {
                (0..load_index(words)?).map(|_| T::load(words)).collect()
            }
        }
    )*};
}

replay_map! {
    HashMap: Hash Eq;
    BTreeMap: Ord;
}
replay_set! {
    HashSet: Hash Eq;
    BTreeSet: Ord;
}

macro_rules! replay_tuple {
    ($($name:ident)+) => {
        impl<$($name: Replay),+> Replay for ($($name,)+) {
            #[allow(non_snake_case)]
            fn save(&self, out: &mut String) {
                let ($($name,)+) = self;
                $($name.save(out);)+
            }
            fn load(words: &mut Words<'_>) -> Option<Self> {
                Some(($($name::load(words)?,)+))
            }
        }
    };
}

replay_tuple!(A);
replay_tuple!(A B);
replay_tuple!(A B C);
replay_tuple!(A B C D);
replay_tuple!(A B C D E);
replay_tuple!(A B C D E F);
replay_tuple!(A B C D E F G);
replay_tuple!(A B C D E F G H);
replay_tuple!(A B C D E F G H I);
replay_tuple!(A B C D E F G H I J);
replay_tuple!(A B C D E F G H I J K);
replay_tuple!(A B C D E F G H I J K L);

/// How a struct or an enum variant holds its fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Unit,
    Tuple,
    Named,
}

/// Observes a struct (`variant` false) or an enum variant of the crate as `derive(Debug)`
/// shows it: `Name`, `Name(a, b)` or `Name { x: a, y: b }`.
pub fn observe_fields(
    name: &str,
    variant: bool,
    style: Style,
    fields: &[(&str, &dyn Observe)],
) -> Ov {
    Ov::Node {
        name: name.to_owned(),
        variant,
        style,
        fields: fields
            .iter()
            .map(|(field, value)| ((*field).to_owned(), value.observe()))
            .collect(),
    }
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
#[derive(Debug, Clone, PartialEq)]
pub enum Obs {
    /// It returned this value, observed by [`Observe`].
    Value(Ov),
    /// It panicked, with this message if the payload is a string.
    Panic(Option<String>),
    /// It did not return before the deadline.
    Timeout,
}

impl Obs {
    /// Whether two calls behaved the same under `norm`: agreeing values, or both panicked
    /// (whatever the messages, unless `norm` compares them), or both timed out.
    pub fn agrees(&self, other: &Obs, norm: &Norm) -> bool {
        match (self, other) {
            (Obs::Value(a), Obs::Value(b)) => norm.same(a, b),
            (Obs::Panic(a), Obs::Panic(b)) => !norm.compare_panic_messages || a == b,
            (Obs::Timeout, Obs::Timeout) => true,
            _ => false,
        }
    }

    fn json(&self) -> String {
        match self {
            Obs::Value(v) => format!("{{\"value\":{}}}", json_string(&v.text())),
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

/// The original's literals: string, character and integer literals of its code, tests and
/// doctests. Set once, before any strategy is made.
static DICTIONARY: std::sync::OnceLock<(&'static [&'static str], &'static [i128])> =
    std::sync::OnceLock::new();

/// Sets the literals that [`string`] and the integer strategies draw from.
pub fn set_dictionary(strings: &'static [&'static str], ints: &'static [i128]) {
    let _ = DICTIONARY.set((strings, ints));
}

fn dictionary() -> (&'static [&'static str], &'static [i128]) {
    DICTIONARY.get().copied().unwrap_or((&[], &[]))
}

/// Strings of up to `max` characters: mostly printable ASCII, sometimes any Unicode, sometimes
/// a mix of both, sometimes [`tokens`], and, when the crate has string literals, often
/// [`words`].
pub fn string(max: usize) -> BoxedStrategy<String> {
    let ascii = proptest::char::range(' ', '~');
    let unicode = any::<char>();
    let mixed = prop_oneof![
        3 => proptest::char::range(' ', '~'),
        1 => any::<char>(),
    ];
    let mut arms = vec![
        (
            3,
            proptest::collection::vec(ascii, 0..=max)
                .prop_map(String::from_iter)
                .boxed(),
        ),
        (
            1,
            proptest::collection::vec(unicode, 0..=max)
                .prop_map(String::from_iter)
                .boxed(),
        ),
        (
            1,
            proptest::collection::vec(mixed, 0..=max)
                .prop_map(String::from_iter)
                .boxed(),
        ),
        (2, tokens(max)),
    ];
    let (strings, _) = dictionary();
    if !strings.is_empty() {
        arms.push((3, words(strings, max)));
    }
    proptest::strategy::Union::new_weighted(arms).boxed()
}

/// Strings made of the crate's literals: one to three of them, with now and then a short
/// [`tokens`] string among them. `"90s"` and `"5m"` from the tests make `"90s5m"`, which a
/// duration parser accepts and random strings almost never are.
pub fn words(strings: &'static [&'static str], max: usize) -> BoxedStrategy<String> {
    let word = prop_oneof![
        4 => proptest::sample::select(strings).prop_map(str::to_owned),
        1 => tokens(3),
    ];
    proptest::collection::vec(word, 1..=3)
        .prop_map(move |words| words.concat().chars().take(max).collect())
        .boxed()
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
    ($($name:ident: $t:ident, $low:expr;)*) => {$(
        /// Integers: uniform over the type, small ones near zero, the extremes, which uniform
        /// sampling almost never reaches, and the crate's integer literals that fit, give or
        /// take one.
        pub fn $name() -> BoxedStrategy<$t> {
            /// One of the literals, give or take one, shrinking toward zero as numbers do
            /// (`select` would only shrink toward the first literal).
            #[derive(Debug)]
            struct Near(Vec<$t>);

            impl Strategy for Near {
                type Tree = proptest::num::$t::BinarySearch;
                type Value = $t;

                fn new_tree(
                    &self,
                    runner: &mut proptest::test_runner::TestRunner,
                ) -> proptest::strategy::NewTree<Self> {
                    let rng = runner.rng();
                    let n = self.0[(rng.next_u64() % self.0.len() as u64) as usize];
                    let shifted = match rng.next_u64() % 3 {
                        0 => n.wrapping_sub(1),
                        1 => n,
                        _ => n.wrapping_add(1),
                    };
                    Ok(proptest::num::$t::BinarySearch::new(shifted))
                }
            }

            let high = (<$t>::MAX as u128).min(1000) as $t;
            let mut arms = vec![
                (4, any::<$t>().boxed()),
                (4, ($low..=high).boxed()),
                (1, Just(0 as $t).boxed()),
                (1, Just(<$t>::MIN).boxed()),
                (1, Just(<$t>::MAX).boxed()),
            ];
            let (_, ints) = dictionary();
            let fit: Vec<$t> = ints.iter().filter_map(|&n| <$t>::try_from(n).ok()).collect();
            if !fit.is_empty() {
                arms.push((3, Near(fit).boxed()));
            }
            proptest::strategy::Union::new_weighted(arms).boxed()
        }
    )*};
}

macro_rules! floats {
    ($($name:ident: $t:ident;)*) => {$(
        /// Floats: any of them, NaN and the infinities included (`any::<f64>()` leaves them
        /// out), whole numbers as tests write them, and values near zero.
        pub fn $name() -> BoxedStrategy<$t> {
            prop_oneof![
                3 => proptest::num::$t::ANY,
                1 => (-100i16..=100).prop_map(<$t>::from),
                1 => -1000.0 as $t..1000.0 as $t,
            ]
            .boxed()
        }
    )*};
}

floats! {
    float_f32: f32;
    float_f64: f64;
}

integers! {
    int_u8: u8, 0; int_u16: u16, 0; int_u32: u32, 0; int_u64: u64, 0; int_u128: u128, 0;
    int_usize: usize, 0;
    int_i8: i8, i8::MIN; int_i16: i16, -1000; int_i32: i32, -1000; int_i64: i64, -1000;
    int_i128: i128, -1000; int_isize: isize, -1000;
}

/// One side of a target: what the original or a rebuild does with an input.
pub type Call<'a, In> = Box<dyn Fn(&In) -> Obs + 'a>;

/// The inputs to evaluate, instead of comparing a pair.
pub struct Evaluate {
    /// The inputs, as [`Replay`] saves them.
    pub inputs: Vec<String>,
    /// The index of the first one to run.
    pub first: usize,
    /// Sides left out on the first one: their calls killed the process before.
    pub skip: Vec<String>,
}

/// One pair's settings, from the command line.
pub struct Run {
    pub evaluate: Option<Evaluate>,
    pub cases: u32,
    pub seed: u64,
    pub timeout: Duration,
    pub progress: PathBuf,
    /// The pair stops at this many distinct divergences.
    pub max_divergences: usize,
    /// Cases run so far, shrinking steps left out.
    ran: Cell<u32>,
    /// Those of them on which the two sides differed.
    diverging: Cell<u32>,
    hung: Cell<u32>,
    /// The lines printed so far, but the summary.
    found: RefCell<Vec<String>>,
}

impl Run {
    pub fn new(cases: u32, seed: u64, timeout: Duration, progress: PathBuf) -> Self {
        Self {
            evaluate: None,
            cases,
            seed,
            timeout,
            progress,
            max_divergences: MAX_DIVERGENCES,
            ran: Cell::new(0),
            diverging: Cell::new(0),
            hung: Cell::new(0),
            found: RefCell::new(Vec::new()),
        }
    }

    /// Runs `f` in a thread of its own and waits for it until the deadline.
    pub fn call<F>(&self, f: F) -> Obs
    where
        F: FnOnce() -> Ov + Send + 'static,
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

    /// The lines printed so far, but the summary: the divergences, or an evaluation.
    pub fn divergences(&self) -> Vec<String> {
        self.found.borrow().clone()
    }

    /// Notes the call about to be made, for molde to read if the process dies during it: the
    /// side, the counts so far, the input (`Debug`, JSON, then saved) and, before the rebuild's
    /// call, what the original did.
    fn mark<V: Debug + Json + Replay>(&self, side: &str, input: &V, original: Option<&Obs>) {
        let original = original.map(Obs::json).unwrap_or_default();
        let _ = std::fs::write(
            &self.progress,
            format!(
                "{side}\n{} {} {}\n{input:?}\n{}\n{}\n{original}",
                self.ran.get(),
                self.hung.get(),
                self.diverging.get(),
                to_json(input),
                save(input)
            ),
        );
    }

    /// Calls both sides on `input`.
    fn both<V: Debug + Json + Replay>(
        &self,
        input: &V,
        orig: &impl Fn(&V) -> Obs,
        rebuild: &impl Fn(&V) -> Obs,
    ) -> (Obs, Obs) {
        self.mark("orig", input, None);
        let o = orig(input);
        self.mark("rebuild", input, Some(&o));
        let r = rebuild(input);
        (o, r)
    }

    /// Runs a target as the command line asks: `rebuild` against the original (the first of
    /// `sides`) on inputs from `strategy`, or every side on the inputs to evaluate. The
    /// summary line, or `None` after an evaluation or if no side is called `rebuild`.
    pub fn target<S>(
        &self,
        rebuild: &str,
        strategy: S,
        sides: &[(&str, Call<'_, S::Value>)],
        norm: Norm,
    ) -> Option<String>
    where
        S: Strategy,
        S::Value: Debug + Json + Replay,
    {
        if let Some(what) = &self.evaluate {
            self.evaluate(what, sides, &norm);
            return None;
        }
        let ((_, orig), rebuilds) = sides.split_first()?;
        let (_, rebuild) = rebuilds.iter().find(|(name, _)| *name == rebuild)?;
        Some(self.pair(strategy, orig, rebuild, norm))
    }

    /// Evaluates the inputs of `what`, in order, and prints a line for each call and one at the
    /// end of each input. Stops after an input where a call did not return: it left a thread
    /// behind, so molde goes on with the next input in another process.
    fn evaluate<V: Debug + Json + Replay>(
        &self,
        what: &Evaluate,
        sides: &[(&str, Call<'_, V>)],
        norm: &Norm,
    ) {
        for (index, input) in what.inputs.iter().enumerate().skip(what.first) {
            let end = match load::<V>(input) {
                Some(input) => {
                    let skip: &[String] = if index == what.first { &what.skip } else { &[] };
                    self.evaluate_one(index, &input, skip, sides, norm);
                    "\"end\":\"completed\""
                }
                None => "\"end\":\"aborted\",\"reason\":\"the saved input does not load\"",
            };
            self.print(format!("{{\"input\":{index},{end}}}"));
            if self.hung.get() > 0 {
                break;
            }
        }
    }

    /// Calls every side on `input` and prints what each did, with the number of its group:
    /// sides in the same group agree under `norm`. A side joins the first group whose first
    /// member it agrees with; the original comes first, so its group is 0 (a tolerance is not
    /// transitive, and agreeing with the original is what counts most).
    fn evaluate_one<V: Debug + Json + Replay>(
        &self,
        index: usize,
        input: &V,
        skip: &[String],
        sides: &[(&str, Call<'_, V>)],
        norm: &Norm,
    ) {
        let mut groups: Vec<Obs> = Vec::new();
        for (side, call) in sides {
            if skip.iter().any(|s| s == side) {
                continue;
            }
            self.mark(side, input, None);
            let did = call(input);
            let shown = did.json();
            let group = groups.iter().position(|first| first.agrees(&did, norm));
            let group = group.unwrap_or_else(|| {
                groups.push(did);
                groups.len() - 1
            });
            self.print(format!(
                "{{\"input\":{index},\"outcome\":{{\"side\":{},\"did\":{shown},\"group\":{group}}}}}",
                json_string(side)
            ));
        }
    }

    /// Prints a line at once, so that it outlives a crash later on.
    fn print(&self, line: String) {
        println!("{line}");
        self.found.borrow_mut().push(line);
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
    /// distinct minimal divergence as it is found, and returns the summary line. The two sides
    /// agree as `norm` says.
    ///
    /// Each search runs until a divergence or the end of the cases left; proptest then shrinks
    /// the input, and the minimal input is run again on both sides, so its observations are
    /// its own. A divergence where a call timed out is not shrunk, and ends the search: every
    /// further attempt could hang another thread.
    ///
    /// When the search stops early (enough divergences, or enough rounds), the cases left run
    /// too, only to count the ones that diverge: the share of diverging cases is then over the
    /// whole budget, whatever the search found.
    pub fn pair<S>(
        &self,
        strategy: S,
        orig: impl Fn(&S::Value) -> Obs,
        rebuild: impl Fn(&S::Value) -> Obs,
        norm: Norm,
    ) -> String
    where
        S: Strategy,
        S::Value: Debug + Json + Replay,
    {
        let mut left = self.cases;
        let mut seen: HashSet<String> = HashSet::new();
        let mut stopped: Option<String> = None;
        let mut round = 0;
        while left > 0 && seen.len() < self.max_divergences && round < MAX_ROUNDS {
            let config = Config {
                cases: left,
                max_shrink_iters: MAX_SHRINK_ITERS,
                failure_persistence: None,
                ..Config::default()
            };
            let mut runner = TestRunner::new_with_rng(config, self.rng(round));
            let cases = Cell::new(0u32);
            let failed = Cell::new(false);
            let unshrinkable: RefCell<Option<(S::Value, Obs, Obs)>> = RefCell::new(None);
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
                if o.agrees(&r, &norm) || (failed.get() && timed_out) {
                    return Ok(());
                }
                if !failed.get() {
                    failed.set(true);
                    self.diverging.set(self.diverging.get() + 1);
                    if timed_out {
                        *unshrinkable.borrow_mut() = Some((input, o, r));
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
                    stopped = Some(aborted(&reason.to_string()));
                    break;
                }
                Err(TestError::Fail(_, minimal)) => minimal,
            };
            let unshrunk = unshrinkable.into_inner();
            let timed_out = unshrunk.is_some();
            let (minimal, o, r, shrunk) = match unshrunk {
                Some((input, o, r)) => (input, o, r, false),
                None => {
                    let (o, r) = self.both(&minimal, &orig, &rebuild);
                    (minimal, o, r, true)
                }
            };
            let shown = format!("{minimal:?}");
            // A minimal input that agrees when run again is nondeterminism, for calibration.
            if !o.agrees(&r, &norm) && seen.insert(shown.clone()) {
                let line = format!(
                    "{{\"divergence\":{{\"input\":{},\"input_json\":{},\"replay\":\"{}\",\
                     \"original\":{},\"rebuilt\":{},\"shrunk\":{shrunk}}}}}",
                    json_string(&shown),
                    to_json(&minimal),
                    save(&minimal),
                    o.json(),
                    r.json()
                );
                self.print(line);
            }
            // Each further hang would leave another thread behind.
            if timed_out {
                left = 0;
            }
            round += 1;
        }
        // A pair that stops at its first divergence (a mutant) has no use for the count.
        if left > 0 && stopped.is_none() && self.max_divergences > 1 {
            stopped = self.count(left, round, &strategy, &orig, &rebuild, &norm);
        }
        let head = format!(
            "{{\"cases\":{},\"diverging\":{},\"hung\":{}",
            self.ran.get(),
            self.diverging.get(),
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

    /// Runs `cases` more cases, without shrinking or printing, to count the ones that diverge.
    /// Ends at the first divergence where a call timed out, as the search does. Returns why it
    /// could not go on, if so.
    fn count<S>(
        &self,
        cases: u32,
        round: u32,
        strategy: &S,
        orig: &impl Fn(&S::Value) -> Obs,
        rebuild: &impl Fn(&S::Value) -> Obs,
        norm: &Norm,
    ) -> Option<String>
    where
        S: Strategy,
        S::Value: Debug + Json + Replay,
    {
        let config = Config {
            cases,
            failure_persistence: None,
            ..Config::default()
        };
        let over = Cell::new(false);
        let result = TestRunner::new_with_rng(config, self.rng(round)).run(strategy, |input| {
            if over.get() {
                return Ok(());
            }
            self.ran.set(self.ran.get() + 1);
            let (o, r) = self.both(&input, orig, rebuild);
            if !o.agrees(&r, norm) {
                self.diverging.set(self.diverging.get() + 1);
                over.set(o == Obs::Timeout || r == Obs::Timeout);
            }
            if self.hung.get() > MAX_HUNG {
                over.set(true);
            }
            Ok(())
        });
        if self.hung.get() > MAX_HUNG {
            return Some(format!("more than {MAX_HUNG} calls did not return"));
        }
        match result {
            Err(TestError::Abort(reason)) => Some(aborted(&reason.to_string())),
            _ => None,
        }
    }
}

/// Why proptest gave up on a strategy.
fn aborted(reason: &str) -> String {
    // The only filters keep what the original's `Deserialize` accepts.
    if reason.contains("local rejects") {
        "the original's `Deserialize` refused almost every generated value of a type built \
         through serde (serde attributes the mirror does not follow?)"
            .to_owned()
    } else {
        reason.to_owned()
    }
}

/// A target's entry point: runs it against the rebuild named, or `None` if there is no such
/// rebuild.
pub type Target = fn(&str, &Run) -> Option<String>;

/// The harness's `main`.
pub fn main(targets: &[Target]) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "evaluate") {
        return evaluate_main(targets, &args[1..]);
    }
    let usage = "usage: molde-harness <target> <rebuild> <cases> <seed> <timeout ms> <progress> \
                 [<max divergences>]";
    let (args, max) = match args.as_slice() {
        [rest @ .., max] if rest.len() == 6 => (rest, max.parse::<usize>().ok().filter(|m| *m > 0)),
        rest => (rest, Some(MAX_DIVERGENCES)),
    };
    let ([target, rebuild, cases, seed, timeout, progress], Some(max)) = (args, max) else {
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
    let mut run = Run::new(
        cases,
        seed,
        Duration::from_millis(timeout),
        PathBuf::from(progress),
    );
    run.max_divergences = max;
    let _ = std::fs::write(&run.progress, "");
    match entry(rebuild, &run) {
        Some(line) => println!("{line}"),
        None => {
            eprintln!("molde-harness: no rebuild {rebuild}");
            std::process::exit(2);
        }
    }
}

/// `molde-harness evaluate ...`: inputs on every side of a target.
fn evaluate_main(targets: &[Target], args: &[String]) {
    let (args, skip) = match args {
        [rest @ .., skip] if rest.len() == 5 => {
            (rest, skip.split(',').map(str::to_owned).collect())
        }
        rest => (rest, Vec::new()),
    };
    let parsed = match args {
        [target, timeout, progress, inputs, first] => target
            .parse::<usize>()
            .ok()
            .and_then(|t| targets.get(t))
            .zip(timeout.parse::<u64>().ok())
            .zip(std::fs::read_to_string(inputs).ok())
            .zip(first.parse::<usize>().ok())
            .map(|(((entry, timeout), inputs), first)| (entry, timeout, progress, inputs, first)),
        _ => None,
    };
    let Some((entry, timeout, progress, inputs, first)) = parsed else {
        eprintln!(
            "usage: molde-harness evaluate <target> <timeout ms> <progress> <inputs file> \
             <first> [<skipped sides>]"
        );
        std::process::exit(2);
    };
    std::panic::set_hook(Box::new(|_| {}));
    let mut run = Run::new(
        0,
        0,
        Duration::from_millis(timeout),
        PathBuf::from(progress),
    );
    run.evaluate = Some(Evaluate {
        inputs: inputs.lines().map(str::to_owned).collect(),
        first,
        skip,
    });
    let _ = std::fs::write(&run.progress, "");
    let _ = entry("", &run);
}
