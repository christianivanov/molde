//! Values of a target's signature as Rust code.
//!
//! An input comes from its saved form (`replay`, which loses nothing), and the original's result
//! from the canonical text of its observation. Both are read by type into a [`Value`], which
//! renders as an expression with the names of the crate it is for: an obfuscated rebuild has
//! other names than the original.

use molde_extract::{Fields, RenameMap, Shape, Ty, UserType};

/// The names a crate's items have in code outside it.
#[derive(Debug, Clone, Copy)]
pub struct Names<'a> {
    /// The library's name.
    pub lib: &'a str,
    /// For an obfuscated crate, how its names changed.
    pub renames: Option<&'a RenameMap>,
}

impl Names<'_> {
    /// `crate::a::b`, from outside.
    pub fn path(&self, path: &str) -> String {
        let mut out = self.lib.to_owned();
        for segment in path.split("::").skip(1) {
            out.push_str("::");
            out.push_str(self.ident(segment));
        }
        out
    }

    fn ident<'a>(&'a self, name: &'a str) -> &'a str {
        self.renames.map_or(name, |map| map.ident(name))
    }
}

/// A value, ready to be written as an expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// Code that is the same everywhere: a number, a boolean, a character, `()`.
    Code(String),
    /// A NaN: no comparison with it holds.
    Nan(String),
    /// A string literal, quotes included.
    Str(String),
    /// The same, as a `String`.
    String(String),
    Vec(Vec<Value>),
    Array(Vec<Value>),
    Tuple(Vec<Value>),
    /// A standard map or set, by its path.
    Collection(&'static str, Vec<Value>),
    None,
    /// `Some`, `Ok` or `Err`.
    Wrapped(&'static str, Box<Value>),
    User {
        path: String,
        variant: Option<String>,
        /// The names of the fields, when they have any.
        names: Option<Vec<String>>,
        fields: Vec<Value>,
    },
    Ref(Box<Value>),
}

impl Value {
    /// The expression, in code that uses `names`.
    pub fn code(&self, names: &Names<'_>) -> String {
        let list = |items: &[Value]| {
            let items: Vec<String> = items.iter().map(|v| v.code(names)).collect();
            items.join(", ")
        };
        match self {
            Value::Code(code) | Value::Nan(code) | Value::Str(code) => code.clone(),
            Value::String(literal) => format!("{literal}.to_owned()"),
            Value::Vec(items) => format!("vec![{}]", list(items)),
            Value::Array(items) => format!("[{}]", list(items)),
            Value::Tuple(items) if items.len() == 1 => format!("({},)", list(items)),
            Value::Tuple(items) => format!("({})", list(items)),
            Value::Collection(path, items) => format!("{path}::from([{}])", list(items)),
            Value::None => "None".to_owned(),
            Value::Wrapped(name, value) => format!("{name}({})", value.code(names)),
            Value::Ref(value) => format!("&{}", value.code(names)),
            Value::User {
                path,
                variant,
                names: fields_named,
                fields,
            } => {
                let mut out = names.path(path);
                if let Some(variant) = variant {
                    out.push_str("::");
                    out.push_str(names.ident(variant));
                }
                match fields_named {
                    Some(named) => {
                        let fields: Vec<String> = named
                            .iter()
                            .zip(fields)
                            .map(|(n, v)| format!("{}: {}", names.ident(n), v.code(names)))
                            .collect();
                        out.push_str(&format!(" {{ {} }}", fields.join(", ")));
                    }
                    None if fields.is_empty() => {}
                    None => out.push_str(&format!("({})", list(fields))),
                }
                out
            }
        }
    }

    /// Whether `test` holds for this value or one inside it.
    pub fn any(&self, test: &impl Fn(&Value) -> bool) -> bool {
        test(self)
            || match self {
                Value::Vec(items)
                | Value::Array(items)
                | Value::Tuple(items)
                | Value::Collection(_, items)
                | Value::User { fields: items, .. } => items.iter().any(|v| v.any(test)),
                Value::Wrapped(_, value) | Value::Ref(value) => value.any(test),
                _ => false,
            }
    }

    /// Whether it is a collection without items, whose type its code does not say.
    pub fn is_empty_collection(&self) -> bool {
        matches!(self, Value::Vec(v) | Value::Array(v) | Value::Collection(_, v) if v.is_empty())
    }
}

/// `ty` as code that uses `names`.
pub fn type_code(ty: &Ty, names: &Names<'_>) -> String {
    let code = |ty: &Ty| type_code(ty, names);
    match ty {
        Ty::Prim { name } => name.clone(),
        Ty::Unit => "()".to_owned(),
        Ty::String => "String".to_owned(),
        Ty::Str => "str".to_owned(),
        Ty::Slice { of } => format!("[{}]", code(of)),
        Ty::Ref { to } => format!("&{}", code(to)),
        Ty::Vec { of } => format!("Vec<{}>", code(of)),
        Ty::Option { of } => format!("Option<{}>", code(of)),
        Ty::Result { ok, err } => format!("Result<{}, {}>", code(ok), code(err)),
        Ty::Tuple { items } => {
            let items: Vec<String> = items.iter().map(|t| code(t) + ",").collect();
            format!("({})", items.join(" "))
        }
        Ty::Array { of, len } => format!("[{}; {len}]", code(of)),
        Ty::HashMap { key, value } => format!("{HASH_MAP}<{}, {}>", code(key), code(value)),
        Ty::BTreeMap { key, value } => format!("{BTREE_MAP}<{}, {}>", code(key), code(value)),
        Ty::HashSet { of } => format!("{HASH_SET}<{}>", code(of)),
        Ty::BTreeSet { of } => format!("{BTREE_SET}<{}>", code(of)),
        Ty::User { path } => names.path(path),
    }
}

const HASH_MAP: &str = "std::collections::HashMap";
const BTREE_MAP: &str = "std::collections::BTreeMap";
const HASH_SET: &str = "std::collections::HashSet";
const BTREE_SET: &str = "std::collections::BTreeSet";

/// Whether iterating over `path` gives another order each time.
pub fn is_hashed(path: &str) -> bool {
    path == HASH_MAP || path == HASH_SET
}

/// Where the parts of a value come from: a saved input or an observation's text. Each method
/// reads what comes next, or gives `None` if it is something else.
trait Source {
    fn prim(&mut self, name: &str) -> Option<Value>;
    /// A string literal, quotes included.
    fn string(&mut self) -> Option<String>;
    /// `len` is the length of an array, which its saved form leaves out.
    fn items(
        &mut self,
        kind: Items,
        len: Option<usize>,
        item: &mut dyn FnMut(&mut Self) -> Option<Value>,
    ) -> Option<Vec<Value>>;
    /// `a, b` in a tuple, or the fields of a struct or a variant.
    fn fields(
        &mut self,
        style: &Style<'_>,
        read: &mut dyn FnMut(&mut Self, usize) -> Option<Value>,
    ) -> Option<Vec<Value>>;
    /// Which of `names` comes next: `None` and `Some`, `Err` and `Ok`, a type's variants.
    fn choice(&mut self, names: &[&str]) -> Option<usize>;
    /// What is around the value of `Some`, `Ok` or `Err`.
    fn open(&mut self) -> Option<()>;
    fn close(&mut self) -> Option<()>;
    /// What is between a map's key and its value.
    fn colon(&mut self) -> Option<()>;
    /// A struct's name.
    fn name(&mut self, name: &str) -> Option<()>;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Items {
    /// `[a, b]`
    List,
    /// `{a, b}`
    Braces,
}

/// How fields are written.
enum Style<'a> {
    /// A tuple of this many items.
    Tuple(usize),
    Unit,
    Parens(usize),
    Named(Vec<&'a str>),
}

/// Reads the values of `tys` from their saved form (`replay`), as [`molde_diff::evaluate`]
/// takes it.
pub fn from_saved(text: &str, tys: &[&Ty], types: &[UserType]) -> Option<Vec<Value>> {
    let mut saved = Saved(text.split_ascii_whitespace());
    let values = tys
        .iter()
        .map(|ty| read(&mut saved, ty, types))
        .collect::<Option<Vec<_>>>()?;
    saved.0.next().is_none().then_some(values)
}

/// Reads a value of type `ty` from the canonical text of an observation.
pub fn from_text(text: &str, ty: &Ty, types: &[UserType]) -> Option<Value> {
    let mut source = Text(text);
    let value = read(&mut source, ty, types)?;
    source.0.is_empty().then_some(value)
}

fn read<S: Source>(from: &mut S, ty: &Ty, types: &[UserType]) -> Option<Value> {
    let collection = |from: &mut S, path, of: &Ty| {
        let items = from.items(Items::Braces, None, &mut |s| read(s, of, types))?;
        Some(Value::Collection(path, items))
    };
    let map = |from: &mut S, path, key: &Ty, value: &Ty| {
        let entries = from.items(Items::Braces, None, &mut |s| {
            let key = read(s, key, types)?;
            s.colon()?;
            Some(Value::Tuple(vec![key, read(s, value, types)?]))
        })?;
        Some(Value::Collection(path, entries))
    };
    let wrapped = |from: &mut S, name, ty: &Ty| {
        from.open()?;
        let value = read(from, ty, types)?;
        from.close()?;
        Some(Value::Wrapped(name, Box::new(value)))
    };
    Some(match ty {
        Ty::Prim { name } => from.prim(name)?,
        Ty::Unit => {
            from.fields(&Style::Tuple(0), &mut |_, _| None)?;
            Value::Code("()".to_owned())
        }
        Ty::String => Value::String(from.string()?),
        Ty::Str => Value::Str(from.string()?),
        Ty::Ref { to } => match read(from, to, types)? {
            literal @ Value::Str(_) => literal,
            value => Value::Ref(Box::new(value)),
        },
        Ty::Slice { of } => {
            Value::Array(from.items(Items::List, None, &mut |s| read(s, of, types))?)
        }
        Ty::Vec { of } => Value::Vec(from.items(Items::List, None, &mut |s| read(s, of, types))?),
        Ty::Array { of, len } => {
            Value::Array(from.items(Items::List, Some(*len), &mut |s| read(s, of, types))?)
        }
        Ty::Option { of } => match from.choice(&["None", "Some"])? {
            0 => Value::None,
            _ => wrapped(from, "Some", of)?,
        },
        Ty::Result { ok, err } => match from.choice(&["Err", "Ok"])? {
            0 => wrapped(from, "Err", err)?,
            _ => wrapped(from, "Ok", ok)?,
        },
        Ty::Tuple { items } => {
            Value::Tuple(from.fields(&Style::Tuple(items.len()), &mut |s, i| {
                read(s, &items[i], types)
            })?)
        }
        Ty::HashMap { key, value } => map(from, HASH_MAP, key, value)?,
        Ty::BTreeMap { key, value } => map(from, BTREE_MAP, key, value)?,
        Ty::HashSet { of } => collection(from, HASH_SET, of)?,
        Ty::BTreeSet { of } => collection(from, BTREE_SET, of)?,
        Ty::User { path } => {
            // The fields of any other type cannot be written from outside the crate.
            let def = types.iter().find(|t| t.path == *path && t.public)?;
            let (variant, fields) = match def.shape.as_ref()? {
                Shape::Struct { fields } => {
                    from.name(&def.name)?;
                    (None, fields)
                }
                Shape::Enum { variants } => {
                    let names: Vec<&str> = variants.iter().map(|v| v.name.as_str()).collect();
                    let variant = &variants[from.choice(&names)?];
                    (Some(variant.name.clone()), &variant.fields)
                }
            };
            let tys = fields.types();
            let (style, names) = match fields {
                Fields::Unit => (Style::Unit, None),
                Fields::Tuple { types } => (Style::Parens(types.len()), None),
                Fields::Named { fields } => (
                    Style::Named(fields.iter().map(|f| f.name.as_str()).collect()),
                    Some(fields.iter().map(|f| f.name.clone()).collect()),
                ),
            };
            Value::User {
                path: path.clone(),
                variant,
                names,
                fields: from.fields(&style, &mut |s, i| read(s, tys[i], types))?,
            }
        }
    })
}

/// A finite float, an infinity or a NaN as code, from its `Debug` text.
fn float(text: &str, ty: &str) -> Value {
    match text {
        "inf" => Value::Code(format!("{ty}::INFINITY")),
        "-inf" => Value::Code(format!("{ty}::NEG_INFINITY")),
        "NaN" => Value::Nan(format!("{ty}::NAN")),
        _ => Value::Code(text.to_owned()),
    }
}

/// The words of a saved input (`Replay` in the harness).
struct Saved<'a>(std::str::SplitAsciiWhitespace<'a>);

impl Saved<'_> {
    fn number<T: std::str::FromStr>(&mut self) -> Option<T> {
        self.0.next()?.parse().ok()
    }

    fn char(&mut self) -> Option<char> {
        char::from_u32(self.number()?)
    }
}

impl Source for Saved<'_> {
    fn prim(&mut self, name: &str) -> Option<Value> {
        Some(match name {
            "char" => Value::Code(format!("{:?}", self.char()?)),
            "f32" => {
                let v = f32::from_bits(self.number()?);
                match float(&format!("{v:?}"), name) {
                    // Another NaN than the constant, sign included.
                    Value::Nan(_) if v.to_bits() != f32::NAN.to_bits() => {
                        Value::Nan(format!("f32::from_bits({:#x})", v.to_bits()))
                    }
                    value => value,
                }
            }
            "f64" => {
                let v = f64::from_bits(self.number()?);
                match float(&format!("{v:?}"), name) {
                    Value::Nan(_) if v.to_bits() != f64::NAN.to_bits() => {
                        Value::Nan(format!("f64::from_bits({:#x})", v.to_bits()))
                    }
                    value => value,
                }
            }
            _ => Value::Code(self.0.next()?.to_owned()),
        })
    }

    fn string(&mut self) -> Option<String> {
        let len: usize = self.number()?;
        let text: String = (0..len).map(|_| self.char()).collect::<Option<_>>()?;
        Some(format!("{text:?}"))
    }

    fn items(
        &mut self,
        _: Items,
        len: Option<usize>,
        item: &mut dyn FnMut(&mut Self) -> Option<Value>,
    ) -> Option<Vec<Value>> {
        let len = match len {
            Some(len) => len,
            None => self.number()?,
        };
        (0..len).map(|_| item(self)).collect()
    }

    fn fields(
        &mut self,
        style: &Style<'_>,
        read: &mut dyn FnMut(&mut Self, usize) -> Option<Value>,
    ) -> Option<Vec<Value>> {
        let len = match style {
            Style::Unit => 0,
            Style::Tuple(n) | Style::Parens(n) => *n,
            Style::Named(names) => names.len(),
        };
        (0..len).map(|i| read(self, i)).collect()
    }

    fn choice(&mut self, names: &[&str]) -> Option<usize> {
        self.number().filter(|i| *i < names.len())
    }

    fn open(&mut self) -> Option<()> {
        Some(())
    }

    fn close(&mut self) -> Option<()> {
        Some(())
    }

    fn colon(&mut self) -> Option<()> {
        Some(())
    }

    fn name(&mut self, _: &str) -> Option<()> {
        Some(())
    }
}

/// The canonical text of a value (`Observe` in the harness), which is its `Debug` text.
struct Text<'a>(&'a str);

impl<'a> Text<'a> {
    fn eat(&mut self, token: &str) -> Option<()> {
        self.0 = self.0.strip_prefix(token)?;
        Some(())
    }

    /// A literal between two `quote`s, them included.
    fn quoted(&mut self, quote: char) -> Option<&'a str> {
        let mut escaped = false;
        let mut chars = self.0.char_indices();
        chars.next().filter(|(_, c)| *c == quote)?;
        for (i, c) in chars {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == quote {
                let (literal, rest) = self.0.split_at(i + 1);
                self.0 = rest;
                return Some(literal);
            }
        }
        None
    }

    /// Up to what cannot be in a number or a name.
    fn word(&mut self) -> Option<&'a str> {
        let end = self
            .0
            .find(|c: char| !(c.is_alphanumeric() || "_-+.#".contains(c)))
            .unwrap_or(self.0.len());
        let (word, rest) = self.0.split_at(end);
        self.0 = rest;
        (!word.is_empty()).then_some(word)
    }
}

impl Source for Text<'_> {
    fn prim(&mut self, name: &str) -> Option<Value> {
        Some(match name {
            "char" => Value::Code(self.quoted('\'')?.to_owned()),
            "f32" | "f64" => float(self.word()?, name),
            _ => Value::Code(self.word()?.to_owned()),
        })
    }

    fn string(&mut self) -> Option<String> {
        self.quoted('"').map(str::to_owned)
    }

    fn items(
        &mut self,
        kind: Items,
        _: Option<usize>,
        item: &mut dyn FnMut(&mut Self) -> Option<Value>,
    ) -> Option<Vec<Value>> {
        let (open, close) = match kind {
            Items::List => ("[", "]"),
            Items::Braces => ("{", "}"),
        };
        self.eat(open)?;
        let mut items = Vec::new();
        while self.eat(close).is_none() {
            if !items.is_empty() {
                self.eat(", ")?;
            }
            items.push(item(self)?);
        }
        Some(items)
    }

    fn fields(
        &mut self,
        style: &Style<'_>,
        read: &mut dyn FnMut(&mut Self, usize) -> Option<Value>,
    ) -> Option<Vec<Value>> {
        let (open, close, len) = match style {
            Style::Unit => return Some(Vec::new()),
            // Without fields, `Debug` prints the name alone.
            Style::Parens(0) => return Some(Vec::new()),
            Style::Named(names) if names.is_empty() => return Some(Vec::new()),
            Style::Tuple(1) => ("(", ",)", 1),
            Style::Tuple(n) | Style::Parens(n) => ("(", ")", *n),
            Style::Named(names) => (" { ", " }", names.len()),
        };
        self.eat(open)?;
        let mut fields = Vec::new();
        for i in 0..len {
            if i > 0 {
                self.eat(", ")?;
            }
            if let Style::Named(names) = style {
                self.eat(names[i])?;
                self.eat(": ")?;
            }
            fields.push(read(self, i)?);
        }
        self.eat(close)?;
        Some(fields)
    }

    fn choice(&mut self, names: &[&str]) -> Option<usize> {
        let word = self.word()?;
        names.iter().position(|n| *n == word)
    }

    fn open(&mut self) -> Option<()> {
        self.eat("(")
    }

    fn close(&mut self) -> Option<()> {
        self.eat(")")
    }

    fn colon(&mut self) -> Option<()> {
        self.eat(": ")
    }

    fn name(&mut self, name: &str) -> Option<()> {
        self.eat(name)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const NAMES: Names<'_> = Names {
        lib: "demo",
        renames: None,
    };

    fn ty(json: serde_json::Value) -> Ty {
        serde_json::from_value(json).unwrap()
    }

    fn prim(name: &str) -> serde_json::Value {
        json!({"kind": "prim", "name": name})
    }

    fn types() -> Vec<UserType> {
        serde_json::from_value(json!([
            {"path": "crate::geom::Shape", "name": "Shape", "public": true, "serde": false,
             "shape": {"kind": "enum", "variants": [
                {"name": "Empty", "fields": {"style": "unit"}},
                {"name": "Dot", "fields": {"style": "tuple", "types": [prim("i8"), {"kind": "string"}]}},
                {"name": "Box", "fields": {"style": "named", "fields": [
                    {"name": "w", "ty": prim("f64")}, {"name": "tag", "ty": prim("char")}]}}
             ]}},
            {"path": "crate::Hidden", "name": "Hidden", "public": false, "serde": true,
             "shape": {"kind": "struct", "fields": {"style": "unit"}}}
        ]))
        .unwrap()
    }

    /// The code of a value, read from its saved form and from its text: the same.
    fn both(ty: &Ty, saved: &str, text: &str) -> String {
        let a = from_saved(saved, &[ty], &types()).unwrap().remove(0);
        let b = from_text(text, ty, &types()).unwrap();
        assert_eq!(a, b);
        let code = a.code(&NAMES);
        syn::parse_str::<syn::Expr>(&code).unwrap();
        syn::parse_str::<syn::Type>(&type_code(ty, &NAMES)).unwrap();
        code
    }

    #[test]
    fn values_become_expressions() {
        let of = |kind: &str, of| ty(json!({"kind": kind, "of": of}));
        assert_eq!(both(&ty(prim("i64")), "-3", "-3"), "-3");
        assert_eq!(both(&ty(prim("char")), "39", "'\\''"), "'\\''");
        assert_eq!(both(&ty(json!({"kind": "unit"})), "", "()"), "()");
        assert_eq!(
            both(
                &ty(json!({"kind": "string"})),
                "4 34 44 32 233",
                "\"\\\", é\""
            ),
            "\"\\\", é\".to_owned()"
        );
        let str_ref = ty(json!({"kind": "ref", "to": {"kind": "str"}}));
        assert_eq!(both(&str_ref, "0", "\"\""), "\"\"");
        let slice = ty(json!({"kind": "ref", "to": {"kind": "slice", "of": prim("f64")}}));
        let bits = |v: f64| v.to_bits();
        assert_eq!(
            both(
                &slice,
                &format!("3 {} {} {}", bits(-0.0), bits(f64::INFINITY), bits(1e-300)),
                "[-0.0, inf, 1e-300]"
            ),
            "&[-0.0, f64::INFINITY, 1e-300]"
        );
        assert_eq!(
            both(&of("vec", prim("u8")), "2 1 2", "[1, 2]"),
            "vec![1, 2]"
        );
        let array = ty(json!({"kind": "array", "of": prim("u8"), "len": 2}));
        assert_eq!(both(&array, "1 2", "[1, 2]"), "[1, 2]");
        let nested = of("option", json!({"kind": "option", "of": prim("u8")}));
        assert_eq!(both(&nested, "1 0", "Some(None)"), "Some(None)");
        let result = ty(json!({"kind": "result", "ok": prim("bool"), "err": {"kind": "unit"}}));
        assert_eq!(both(&result, "1 true", "Ok(true)"), "Ok(true)");
        assert_eq!(both(&result, "0", "Err(())"), "Err(())");
        let one = ty(json!({"kind": "tuple", "items": [prim("u8")]}));
        assert_eq!(both(&one, "7", "(7,)"), "(7,)");
        let map = ty(json!({"kind": "b_tree_map", "key": prim("u8"), "value": prim("bool")}));
        assert_eq!(
            both(&map, "2 1 true 2 false", "{1: true, 2: false}"),
            "std::collections::BTreeMap::from([(1, true), (2, false)])"
        );
        assert_eq!(
            both(&of("hash_set", prim("u8")), "0", "{}"),
            "std::collections::HashSet::from([])"
        );
    }

    #[test]
    fn values_of_the_crate_use_its_names() {
        let shape = ty(json!({"kind": "user", "path": "crate::geom::Shape"}));
        assert_eq!(both(&shape, "0", "Empty"), "demo::geom::Shape::Empty");
        assert_eq!(
            both(&shape, "1 -1 1 97", "Dot(-1, \"a\")"),
            "demo::geom::Shape::Dot(-1, \"a\".to_owned())"
        );
        let bits = 0.5f64.to_bits();
        let saved = format!("2 {bits} 120");
        let text = "Box { w: 0.5, tag: 'x' }";
        assert_eq!(
            both(&shape, &saved, text),
            "demo::geom::Shape::Box { w: 0.5, tag: 'x' }"
        );
        let renames: RenameMap = serde_json::from_value(json!({
            "crate_name": "demo", "new_crate_name": "target_crate",
            "idents": {"Shape": "Type1", "Box": "Var1", "w": "field1"}, "files": {}
        }))
        .unwrap();
        let names = Names {
            lib: "target_crate",
            renames: Some(&renames),
        };
        assert_eq!(
            from_text(text, &shape, &types()).unwrap().code(&names),
            "target_crate::geom::Type1::Var1 { field1: 0.5, tag: 'x' }"
        );
        // Nobody outside the crate can write this one.
        let hidden = ty(json!({"kind": "user", "path": "crate::Hidden"}));
        assert_eq!(from_text("Hidden", &hidden, &types()), None);
    }

    #[test]
    fn a_nan_keeps_its_bits() {
        let f = ty(prim("f64"));
        let code = |bits: u64| from_saved(&bits.to_string(), &[&f], &[]).unwrap()[0].code(&NAMES);
        assert_eq!(code(f64::NAN.to_bits()), "f64::NAN");
        assert_eq!(
            code(f64::NAN.to_bits() | 1 << 63),
            "f64::from_bits(0xfff8000000000000)"
        );
    }

    #[test]
    fn text_that_does_not_fit_is_refused() {
        let n = ty(prim("u8"));
        assert_eq!(from_text("1, 2", &n, &[]), None);
        assert_eq!(from_text("", &n, &[]), None);
        assert_eq!(from_saved("1 2", &[&n], &[]), None);
    }
}
