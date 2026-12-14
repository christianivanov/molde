//! Doctests (SPEC §5.1.5): finding them in doc comments, turning them into ordinary tests, and
//! removing them from the docs.
//!
//! At L0 the agent sees no docs, so doctests would vanish with them. Instead, every doctest becomes
//! a `#[test]` function in an integration test file, the way rustdoc would have wrapped it, and
//! the runnable code blocks leave the docs at every level. The set of visible tests is then the
//! same at L0, L1 and L2, so comparing levels measures the docs alone.
//!
//! What counts as a doctest follows rustdoc: a fenced code block (```` ``` ```` or `~~~`) whose info
//! string is empty or names only `rust` and rustdoc attributes. `ignore`, `compile_fail` and
//! `test_harness` blocks, and blocks in other languages, are not doctests and stay in the docs.
//! Indented code blocks and docs that are not string literals (`include_str!`) are not looked at.

use proc_macro2::Span;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Attribute, Expr, ExprLit, Lit, LitStr, Meta, Token};

use crate::attrs::{cfg_predicates, item_is_test_only};
use crate::eligibility::tokens_to_string;

/// How rustdoc would run a doctest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DoctestKind {
    Run,
    ShouldPanic,
    /// `no_run`: compiled, not run.
    CompileOnly,
}

/// A doctest found in the docs of an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Doctest {
    /// The documented item and the block's position in its docs, such as `crate::slugify#0`.
    pub id: String,
    pub kind: DoctestKind,
    /// The code as rustdoc compiles it: hidden lines (`# ...`) included, unmarked.
    pub code: String,
    /// The `#[cfg(...)]` predicates of the documented item and the items around it. Rustdoc only
    /// tests the docs of items that are compiled in, so the test carries them too.
    pub cfg: Vec<String>,
}

/// The literal doc text of `attrs`, one line per line.
#[cfg(test)]
fn doc_lines(attrs: &[Attribute]) -> Vec<String> {
    attrs
        .iter()
        .filter_map(literal_doc)
        .flat_map(|text| text.split('\n').map(str::to_owned).collect::<Vec<_>>())
        .collect()
}

fn literal_doc(attr: &Attribute) -> Option<String> {
    match &attr.meta {
        Meta::NameValue(nv) if nv.path.is_ident("doc") => match &nv.value {
            Expr::Lit(ExprLit {
                lit: Lit::Str(s), ..
            }) => Some(s.value()),
            _ => None,
        },
        _ => None,
    }
}

/// A fenced code block: lines `start..end` of the doc text, fences included.
struct Fence {
    start: usize,
    end: usize,
    info: String,
    body: Vec<String>,
}

fn fences(lines: &[String]) -> Vec<Fence> {
    let mut found = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = &lines[i];
        let indent = line.len() - line.trim_start().len();
        let trimmed = line.trim_start();
        let Some(marker) = ['`', '~']
            .into_iter()
            .find(|&c| trimmed.starts_with(&c.to_string().repeat(3)))
        else {
            i += 1;
            continue;
        };
        let width = trimmed.chars().take_while(|&c| c == marker).count();
        let info = trimmed[width..].trim().to_owned();
        let mut body = Vec::new();
        let mut j = i + 1;
        let mut closed = false;
        while j < lines.len() {
            let candidate = lines[j].trim();
            if candidate.chars().take_while(|&c| c == marker).count() >= width
                && candidate.chars().all(|c| c == marker)
            {
                closed = true;
                break;
            }
            // Remove up to the fence's own indentation.
            let line = &lines[j];
            let strip = line
                .char_indices()
                .take(indent)
                .take_while(|(_, c)| c.is_whitespace())
                .count();
            body.push(line[strip..].to_owned());
            j += 1;
        }
        found.push(Fence {
            start: i,
            end: if closed { j + 1 } else { j },
            info,
            body,
        });
        i = if closed { j + 1 } else { j };
    }
    found
}

/// What the info string of a block makes of it. `None`: not a doctest.
fn kind(info: &str) -> Option<DoctestKind> {
    let mut kind = DoctestKind::Run;
    for token in info
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
    {
        match token {
            "rust" | "allow_fail" | "standalone_crate" => {}
            "should_panic" => kind = DoctestKind::ShouldPanic,
            "no_run" => kind = DoctestKind::CompileOnly,
            "ignore" | "compile_fail" | "test_harness" => return None,
            t if t.starts_with("ignore-") => return None,
            t if t.starts_with("edition") => {}
            // Error codes go with `compile_fail`; classes like `{.example}` are cosmetic.
            t if t.len() > 1
                && t.starts_with('E')
                && t[1..].chars().all(|c| c.is_ascii_digit()) => {}
            t if t.starts_with('{') || t.starts_with('.') => {}
            _ => return None,
        }
    }
    Some(kind)
}

/// Rustdoc's hidden lines: `# code` and a lone `#` are compiled but not shown; `##` escapes a
/// line that really starts with `#`.
fn unhide(line: &str) -> String {
    let indent = &line[..line.len() - line.trim_start().len()];
    let trimmed = line.trim_start();
    if trimmed == "#" {
        String::new()
    } else if let Some(rest) = trimmed.strip_prefix("##") {
        format!("{indent}#{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("# ") {
        format!("{indent}{rest}")
    } else {
        line.to_owned()
    }
}

/// Where a line of docs comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// A literal `doc` attribute.
    Plain,
    /// A `cfg_attr(predicate, doc = "...")` whose predicate is not a `not(...)`.
    CfgAttr,
}

/// The docs of `attrs` as one stream of lines, in attribute order, each with the index of its
/// attribute. Docs behind `cfg_attr` take part, except those under `not(...)`: crates write
/// ```` #[cfg_attr(feature = "x", doc = "```")] ```` with a `not(feature = "x")` twin that marks the
/// block `ignore`, and the stream follows the side where the feature is on.
fn doc_stream(attrs: &[Attribute]) -> Vec<(usize, Origin, String)> {
    let mut stream = Vec::new();
    for (i, attr) in attrs.iter().enumerate() {
        let (origin, text) = if let Some(text) = literal_doc(attr) {
            (Origin::Plain, text)
        } else if let Some((predicate, text)) = cfg_attr_doc(attr) {
            if predicate.starts_with("not") {
                continue;
            }
            (Origin::CfgAttr, text)
        } else {
            continue;
        };
        stream.extend(text.split('\n').map(|l| (i, origin, l.to_owned())));
    }
    stream
}

/// The doctests in the docs of one item, in order. A block that takes lines from a `cfg_attr`
/// doc adds its predicate.
fn doctests_of(attrs: &[Attribute], item: &str, cfg: &[String], out: &mut Vec<Doctest>) {
    let stream = doc_stream(attrs);
    let lines = unindent(&stream);
    for (index, (fence, kind)) in fences(&lines)
        .into_iter()
        .filter_map(|f| kind(&f.info).map(|k| (f, k)))
        .enumerate()
    {
        let code = fence
            .body
            .iter()
            .map(|l| unhide(l))
            .collect::<Vec<_>>()
            .join("\n");
        let mut cfg = cfg.to_vec();
        for (attr, origin, _) in &stream[fence.start..fence.end] {
            if *origin == Origin::CfgAttr
                && let Some((predicate, _)) = cfg_attr_doc(&attrs[*attr])
                && !cfg.contains(&predicate)
            {
                cfg.push(predicate);
            }
        }
        out.push(Doctest {
            id: format!("{item}#{index}"),
            kind,
            code,
            cfg,
        });
    }
}

/// The lines of `stream` without their common indentation, the way rustdoc removes it: when
/// literal docs and `cfg_attr` docs mix, a `cfg_attr` line counts as one space more indented.
fn unindent(stream: &[(usize, Origin, String)]) -> Vec<String> {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let mixed = stream.iter().any(|(_, o, _)| *o == Origin::Plain)
        && stream.iter().any(|(_, o, _)| *o == Origin::CfgAttr);
    let extra = |o: Origin| usize::from(mixed && o == Origin::CfgAttr);
    let min = stream
        .iter()
        .filter(|(_, _, l)| !l.trim().is_empty())
        .map(|(_, o, l)| indent(l) + extra(*o))
        .min()
        .unwrap_or(0);
    stream
        .iter()
        .map(|(_, o, l)| {
            let strip = min.saturating_sub(extra(*o)).min(indent(l));
            l[strip..].to_owned()
        })
        .collect()
}

/// A doc behind `#[cfg_attr(predicate, doc = "...")]`: the predicate as token text, and the doc.
pub(crate) fn cfg_attr_doc(attr: &Attribute) -> Option<(String, String)> {
    let (predicate, metas) = cfg_attr_metas(attr)?;
    match metas.as_slice() {
        [Meta::NameValue(nv)] if nv.path.is_ident("doc") => match &nv.value {
            Expr::Lit(ExprLit {
                lit: Lit::Str(s), ..
            }) => Some((tokens_to_string(&predicate), s.value())),
            _ => None,
        },
        _ => None,
    }
}

/// Whether `attr` is a `cfg_attr` that only adds `doc` attributes.
pub(crate) fn is_cfg_attr_doc(attr: &Attribute) -> bool {
    cfg_attr_metas(attr).is_some_and(|(_, metas)| {
        !metas.is_empty() && metas.iter().all(|m| m.path().is_ident("doc"))
    })
}

fn cfg_attr_metas(attr: &Attribute) -> Option<(Meta, Vec<Meta>)> {
    let Meta::List(list) = &attr.meta else {
        return None;
    };
    if !list.path.is_ident("cfg_attr") {
        return None;
    }
    let metas = list
        .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
        .ok()?;
    let mut metas = metas.into_iter();
    let predicate = metas.next()?;
    Some((predicate, metas.collect()))
}

fn doc_literal(text: &str) -> Expr {
    Expr::Lit(ExprLit {
        attrs: Vec::new(),
        lit: Lit::Str(LitStr::new(text, Span::call_site())),
    })
}

/// Removes the doctests from the docs, leaving the prose and the other code blocks. Literal docs
/// are rewritten as one attribute per line; a `cfg_attr` doc keeps its predicate and loses the
/// lines of its doctests, or goes if none is left, and so does a `not(...)` twin that sits inside
/// a removed block. Blank lines left at the start or end, and runs of blank lines, are dropped.
pub(crate) fn strip_doctests(attrs: &mut Vec<Attribute>) {
    let stream = doc_stream(attrs);
    let lines: Vec<String> = stream.iter().map(|(_, _, l)| l.clone()).collect();
    let doctests: Vec<Fence> = fences(&lines)
        .into_iter()
        .filter(|f| kind(&f.info).is_some())
        .collect();
    if doctests.is_empty() {
        return;
    }
    let mut removed = vec![false; lines.len()];
    let mut removed_attrs: Vec<(usize, usize)> = Vec::new();
    for fence in &doctests {
        removed[fence.start..fence.end].fill(true);
        if fence.end > fence.start {
            removed_attrs.push((stream[fence.start].0, stream[fence.end - 1].0));
        }
    }
    // The lines kept, without the extra blank lines.
    let mut kept: Vec<usize> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if removed[i] {
            continue;
        }
        let blank = line.trim().is_empty();
        let previous_blank = kept.last().is_none_or(|&k| lines[k].trim().is_empty());
        if !(blank && previous_blank) {
            kept.push(i);
        }
    }
    while kept.last().is_some_and(|&k| lines[k].trim().is_empty()) {
        kept.pop();
    }
    let mut kept_by_attr: Vec<Vec<&str>> = vec![Vec::new(); attrs.len()];
    for k in kept {
        kept_by_attr[stream[k].0].push(&lines[k]);
    }
    let in_stream: Vec<bool> = (0..attrs.len())
        .map(|i| stream.iter().any(|(a, _, _)| *a == i))
        .collect();
    let mut rest = Vec::new();
    for (i, attr) in std::mem::take(attrs).into_iter().enumerate() {
        if in_stream[i] {
            if literal_doc(&attr).is_some() {
                for line in &kept_by_attr[i] {
                    let mut attr = attr.clone();
                    if let Meta::NameValue(nv) = &mut attr.meta {
                        nv.value = doc_literal(line);
                    }
                    rest.push(attr);
                }
            } else if !kept_by_attr[i].is_empty()
                && let Some((predicate, _)) = cfg_attr_metas(&attr)
            {
                let value = doc_literal(&kept_by_attr[i].join("\n"));
                let mut attr = attr;
                attr.meta = syn::parse_quote!(cfg_attr(#predicate, doc = #value));
                rest.push(attr);
            }
        } else if cfg_attr_doc(&attr).is_some()
            && removed_attrs.iter().any(|&(a, b)| a <= i && i <= b)
        {
            // A `not(...)` twin inside a removed block.
        } else {
            rest.push(attr);
        }
    }
    *attrs = rest;
}

/// Collects the doctests of a library file whose module path is `module`, and that is compiled
/// when the predicates `cfg` hold.
pub(crate) fn collect(file: &syn::File, module: &str, cfg: &[String], out: &mut Vec<Doctest>) {
    let mut cfg = cfg.to_vec();
    cfg.extend(cfg_predicates(&file.attrs));
    doctests_of(&file.attrs, module, &cfg, out);
    let mut collector = Collector {
        path: vec![module.to_owned()],
        cfg,
        out,
    };
    for item in &file.items {
        collector.visit_item(item);
    }
}

struct Collector<'a> {
    path: Vec<String>,
    /// The predicates of the items being visited.
    cfg: Vec<String>,
    out: &'a mut Vec<Doctest>,
}

impl Collector<'_> {
    fn docs(&mut self, attrs: &[Attribute], name: &str) {
        let id = format!("{}::{name}", self.path.join("::"));
        let mut cfg = self.cfg.clone();
        cfg.extend(cfg_predicates(attrs));
        doctests_of(attrs, &id, &cfg, self.out);
    }

    /// Visits what is inside the item `name` with attributes `attrs`.
    fn within<F: FnOnce(&mut Self)>(&mut self, name: String, attrs: &[Attribute], f: F) {
        let depth = self.cfg.len();
        self.cfg.extend(cfg_predicates(attrs));
        self.path.push(name);
        f(self);
        self.path.pop();
        self.cfg.truncate(depth);
    }
}

impl<'ast> Visit<'ast> for Collector<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if item_is_test_only(item) {
            return;
        }
        match item {
            syn::Item::Fn(i) => self.docs(&i.attrs, &i.sig.ident.to_string()),
            syn::Item::Const(i) => self.docs(&i.attrs, &i.ident.to_string()),
            syn::Item::Static(i) => self.docs(&i.attrs, &i.ident.to_string()),
            syn::Item::Type(i) => self.docs(&i.attrs, &i.ident.to_string()),
            syn::Item::Macro(i) => {
                let name = i
                    .ident
                    .as_ref()
                    .map_or_else(|| tokens_to_string(&i.mac.path), ToString::to_string);
                self.docs(&i.attrs, &name);
            }
            syn::Item::Struct(i) => {
                let name = i.ident.to_string();
                self.docs(&i.attrs, &name);
                self.within(name, &i.attrs, |this| visit::visit_item_struct(this, i));
            }
            syn::Item::Enum(i) => {
                let name = i.ident.to_string();
                self.docs(&i.attrs, &name);
                self.within(name, &i.attrs, |this| visit::visit_item_enum(this, i));
            }
            syn::Item::Union(i) => {
                let name = i.ident.to_string();
                self.docs(&i.attrs, &name);
                self.within(name, &i.attrs, |this| visit::visit_item_union(this, i));
            }
            syn::Item::Trait(i) => {
                let name = i.ident.to_string();
                self.docs(&i.attrs, &name);
                self.within(name, &i.attrs, |this| visit::visit_item_trait(this, i));
            }
            syn::Item::Mod(i) => {
                let name = i.ident.to_string();
                self.docs(&i.attrs, &name);
                if let Some((_, items)) = &i.content {
                    self.within(name, &i.attrs, |this| {
                        for item in items {
                            this.visit_item(item);
                        }
                    });
                }
            }
            syn::Item::Impl(i) => {
                let name = match &i.trait_ {
                    Some((path, _)) => format!(
                        "<{} as {}>",
                        tokens_to_string(&i.self_ty),
                        tokens_to_string(path)
                    ),
                    None => tokens_to_string(&i.self_ty),
                };
                self.docs(&i.attrs, &name);
                self.within(name, &i.attrs, |this| visit::visit_item_impl(this, i));
            }
            _ => {}
        }
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        match item {
            syn::ImplItem::Fn(i) if !crate::attrs::is_test_only(&i.attrs) => {
                self.docs(&i.attrs, &i.sig.ident.to_string());
            }
            syn::ImplItem::Const(i) => self.docs(&i.attrs, &i.ident.to_string()),
            syn::ImplItem::Type(i) => self.docs(&i.attrs, &i.ident.to_string()),
            _ => {}
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        match item {
            syn::TraitItem::Fn(i) => self.docs(&i.attrs, &i.sig.ident.to_string()),
            syn::TraitItem::Const(i) => self.docs(&i.attrs, &i.ident.to_string()),
            syn::TraitItem::Type(i) => self.docs(&i.attrs, &i.ident.to_string()),
            _ => {}
        }
    }

    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        let name = variant.ident.to_string();
        self.docs(&variant.attrs, &name);
        self.within(name, &variant.attrs, |this| {
            visit::visit_variant(this, variant)
        });
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        if let Some(ident) = &field.ident {
            self.docs(&field.attrs, &ident.to_string());
        }
    }

    /// Items inside function bodies have docs rustdoc does not test.
    fn visit_block(&mut self, _: &'ast syn::Block) {}
}

/// A doctest as a test function named `name`, wrapped the way rustdoc wraps it:
/// - with `fn main` in the code, the code goes in the test and `main` is called (a `main` that
///   returns `Result` must return `Ok`);
/// - ending with `Ok(())` (as in `Ok::<(), Error>(())`), the code goes in a function returning a
///   `Result`, so `?` works, and the test unwraps it;
/// - otherwise the code is the test's body.
///
/// The test has the `#[cfg]` of the documented item, so it exists when the item does.
/// `should_panic` blocks get `#[should_panic]`; `no_run` blocks become a function that is compiled
/// and never called. `None` if the result does not parse.
pub(crate) fn as_test(doctest: &Doctest, name: &str) -> Option<String> {
    let code = &doctest.code;
    let body = if code.contains("fn main") {
        format!(
            "{code}\n\
             trait MoldeTermination {{ fn molde_check(self); }}\n\
             impl MoldeTermination for () {{ fn molde_check(self) {{}} }}\n\
             impl<E: ::core::fmt::Debug> MoldeTermination for ::core::result::Result<(), E> {{\n\
                 fn molde_check(self) {{ self.unwrap(); }}\n\
             }}\n\
             main().molde_check();"
        )
    } else if ends_with_ok_unit(code) {
        format!(
            "fn _inner() -> ::core::result::Result<(), impl ::core::fmt::Debug> {{\n{code}\n}}\n\
             _inner().unwrap();"
        )
    } else {
        code.clone()
    };
    let cfg = match doctest.cfg.as_slice() {
        [] => String::new(),
        [one] => format!("#[cfg({one})]\n"),
        all => format!("#[cfg(all({}))]\n", all.join(", ")),
    };
    let header = match doctest.kind {
        DoctestKind::Run => "#[test]\n",
        DoctestKind::ShouldPanic => "#[test]\n#[should_panic]\n",
        DoctestKind::CompileOnly => "#[allow(dead_code)]\n",
    };
    let text = format!("{cfg}{header}fn {name}() {{\n{body}\n}}\n");
    syn::parse_str::<syn::ItemFn>(&text).ok().map(|_| text)
}

fn ends_with_ok_unit(code: &str) -> bool {
    code.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .is_some_and(|l| {
            let l = l.trim();
            l.starts_with("Ok") && l.ends_with("(())")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(source: &str) -> Vec<Doctest> {
        let file = syn::parse_file(source).unwrap();
        let mut out = Vec::new();
        collect(&file, "crate", &[], &mut out);
        out
    }

    #[test]
    fn docs_behind_cfg_attr_have_doctests_too() {
        let source = r#"
/// ```
/// a();
/// ```
#[cfg_attr(feature = "std", doc = "Prose.\n\n```\nb();\n```")]
#[cfg_attr(feature = "alloc", doc = "```\nc();\n```")]
pub fn f() {}
"#;
        let docs = found(source);
        let ids: Vec<&str> = docs.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["crate::f#0", "crate::f#1", "crate::f#2"]);
        assert!(docs[0].cfg.is_empty());
        assert_eq!(docs[1].cfg, ["feature = \"std\""]);
        assert_eq!(docs[2].code, "c();");

        let mut item: syn::ItemFn = syn::parse_str(source).unwrap();
        strip_doctests(&mut item.attrs);
        assert_eq!(item.attrs.len(), 1, "only the std prose is left");
        assert_eq!(
            cfg_attr_doc(&item.attrs[0]),
            Some(("feature = \"std\"".to_owned(), "Prose.".to_owned()))
        );
    }

    #[test]
    fn a_fence_opened_behind_cfg_attr_follows_the_feature() {
        let source = r#"
/// Intro.
///
#[cfg_attr(feature = "alloc", doc = "```")]
#[cfg_attr(not(feature = "alloc"), doc = "```ignore")]
/// let v = vec![1];
/// ```
///
/// Outro.
#[inline]
pub fn f() {}
"#;
        let docs = found(source);
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].code, "let v = vec![1];");
        assert_eq!(docs[0].cfg, ["feature = \"alloc\""]);

        let mut item: syn::ItemFn = syn::parse_str(source).unwrap();
        strip_doctests(&mut item.attrs);
        assert_eq!(doc_lines(&item.attrs), [" Intro.", "", " Outro."]);
        assert_eq!(item.attrs.len(), 4, "three doc lines and #[inline]");
    }

    #[test]
    fn doctests_carry_the_cfg_of_their_items() {
        let docs = found(
            r#"
#[cfg(feature = "a")]
pub mod m {
    #[cfg(unix)]
    impl S {
        /// ```
        /// f();
        /// ```
        pub fn f() {}
    }
}

/// ```
/// g();
/// ```
pub fn g() {}
"#,
        );
        let cfgs: Vec<&[String]> = docs.iter().map(|d| d.cfg.as_slice()).collect();
        assert_eq!(cfgs[0], ["feature = \"a\"", "unix"]);
        assert!(cfgs[1].is_empty());
        let test = as_test(&docs[0], "t").unwrap();
        assert!(
            test.starts_with("#[cfg(all(feature = \"a\", unix))]\n#[test]"),
            "{test}"
        );
        let file =
            syn::parse_file("#![cfg(feature = \"b\")]\n//! ```\n//! h();\n//! ```\n").unwrap();
        let mut out = Vec::new();
        collect(&file, "crate::n", &["windows".to_owned()], &mut out);
        assert_eq!(out[0].cfg, ["windows", "feature = \"b\""]);
        assert!(
            as_test(&out[0], "t")
                .unwrap()
                .starts_with("#[cfg(all(windows, feature = \"b\"))]")
        );
    }

    #[test]
    fn finds_runnable_blocks_only() {
        let docs = found(
            r#"
/// Text.
///
/// ```
/// assert!(true);
/// ```
///
/// ```rust,should_panic
/// panic!();
/// ```
///
/// ```no_run
/// loop {}
/// ```
///
/// ```ignore
/// not compiled
/// ```
///
/// ```text
/// prose
/// ```
///
/// ```compile_fail,E0308
/// let x: u8 = "a";
/// ```
///
/// ~~~edition2021
/// let y = 1;
/// ~~~
pub fn f() {}
"#,
        );
        let summary: Vec<(&str, DoctestKind, &str)> = docs
            .iter()
            .map(|d| (d.id.as_str(), d.kind, d.code.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                ("crate::f#0", DoctestKind::Run, "assert!(true);"),
                ("crate::f#1", DoctestKind::ShouldPanic, "panic!();"),
                ("crate::f#2", DoctestKind::CompileOnly, "loop {}"),
                ("crate::f#3", DoctestKind::Run, "let y = 1;"),
            ]
        );
    }

    #[test]
    fn finds_docs_everywhere_but_tests_and_bodies() {
        let docs = found(
            r#"
//! ```
//! crate_level();
//! ```

/// ```
/// s();
/// ```
pub struct S {
    /// ```
    /// field();
    /// ```
    pub x: u8,
}

impl S {
    /// ```
    /// method();
    /// ```
    pub fn new() -> S {
        /// ```
        /// inside_a_body();
        /// ```
        fn hidden() {}
        S { x: 0 }
    }
}

pub mod m {
    /// ```
    /// nested();
    /// ```
    pub enum E {
        /// ```
        /// variant();
        /// ```
        A,
    }
}

#[cfg(test)]
mod tests {
    /// ```
    /// in_tests();
    /// ```
    fn t() {}
}
"#,
        );
        let ids: Vec<&str> = docs.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "crate#0",
                "crate::S#0",
                "crate::S::x#0",
                "crate::S::new#0",
                "crate::m::E#0",
                "crate::m::E::A#0",
            ]
        );
    }

    #[test]
    fn resolves_hidden_lines_and_indentation() {
        let docs = found(
            "///   ```\n///   # use x::y;\n///   #\n///   ## not hidden\n///   let a = 1;\n///   ```\npub fn f() {}",
        );
        assert_eq!(docs[0].code, "use x::y;\n\n# not hidden\nlet a = 1;");
    }

    #[test]
    fn strips_doctests_but_keeps_prose_and_other_blocks() {
        let mut item: syn::ItemFn = syn::parse_str(
            "/// Intro.\n///\n/// ```\n/// assert!(true);\n/// ```\n///\n/// More.\n///\n/// ```text\n/// keep\n/// ```\n#[inline]\nfn f() {}",
        )
        .unwrap();
        strip_doctests(&mut item.attrs);
        let lines = doc_lines(&item.attrs);
        assert_eq!(
            lines,
            [" Intro.", "", " More.", "", " ```text", " keep", " ```"]
        );
        assert!(item.attrs.last().unwrap().path().is_ident("inline"));
    }

    #[test]
    fn docs_without_doctests_are_untouched() {
        let mut item: syn::ItemFn = syn::parse_str("/** Block\n docs */\nfn f() {}").unwrap();
        let before = doc_lines(&item.attrs);
        strip_doctests(&mut item.attrs);
        assert_eq!(doc_lines(&item.attrs), before);
        assert_eq!(item.attrs.len(), 1);
    }

    fn doctest(kind: DoctestKind, code: &str) -> Doctest {
        Doctest {
            id: "crate::f#0".to_owned(),
            kind,
            code: code.to_owned(),
            cfg: Vec::new(),
        }
    }

    #[test]
    fn wraps_like_rustdoc() {
        let plain = as_test(&doctest(DoctestKind::Run, "assert!(true);"), "doctest_f").unwrap();
        assert_eq!(plain, "#[test]\nfn doctest_f() {\nassert!(true);\n}\n");

        let panics = as_test(&doctest(DoctestKind::ShouldPanic, "panic!();"), "t").unwrap();
        assert!(panics.starts_with("#[test]\n#[should_panic]\nfn t()"));

        let compile_only = as_test(&doctest(DoctestKind::CompileOnly, "loop {}"), "t").unwrap();
        assert!(compile_only.starts_with("#[allow(dead_code)]\nfn t()"));

        let question = as_test(
            &doctest(
                DoctestKind::Run,
                "let n: u8 = \"1\".parse()?;\nOk::<(), std::num::ParseIntError>(())",
            ),
            "t",
        )
        .unwrap();
        assert!(question.contains("fn _inner()") && question.contains("_inner().unwrap();"));

        let main = as_test(
            &doctest(
                DoctestKind::Run,
                "fn main() -> Result<(), String> { Ok(()) }",
            ),
            "t",
        )
        .unwrap();
        assert!(main.contains("main().molde_check();"));

        assert_eq!(as_test(&doctest(DoctestKind::Run, "let x = ;"), "t"), None);
    }
}
