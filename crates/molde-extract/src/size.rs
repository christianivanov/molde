//! How much code a function body has, to weigh functions in the crate's index (SPEC §6).

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};

/// The nodes in the syntax tree of `block`: statements, expressions, patterns and types, the
/// ones inside others included. Macro arguments have no tree, so each of their tokens counts.
pub(crate) fn nodes(block: &syn::Block) -> usize {
    let mut count = Count(0);
    count.visit_block(block);
    count.0
}

struct Count(usize);

impl<'ast> Visit<'ast> for Count {
    fn visit_stmt(&mut self, node: &'ast syn::Stmt) {
        self.0 += 1;
        visit::visit_stmt(self, node);
    }

    fn visit_expr(&mut self, node: &'ast syn::Expr) {
        self.0 += 1;
        visit::visit_expr(self, node);
    }

    fn visit_pat(&mut self, node: &'ast syn::Pat) {
        self.0 += 1;
        visit::visit_pat(self, node);
    }

    fn visit_type(&mut self, node: &'ast syn::Type) {
        self.0 += 1;
        visit::visit_type(self, node);
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        self.0 += leaves(node.tokens.clone());
    }
}

fn leaves(tokens: TokenStream) -> usize {
    tokens
        .into_iter()
        .map(|tree| match tree {
            TokenTree::Group(group) => leaves(group.stream()),
            _ => 1,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_nested_node_counts() {
        assert_eq!(nodes(&syn::parse_quote!({})), 0);
        // The statement and its expression.
        assert_eq!(nodes(&syn::parse_quote!({ x })), 2);
        // The statement, the sum and its two operands.
        assert_eq!(nodes(&syn::parse_quote!({ a + 1 })), 4);
        // `let`, the typed pattern, the name, the type and the value.
        assert_eq!(
            nodes(&syn::parse_quote!({
                let x: u8 = 1;
            })),
            5
        );
        // The macro's three tokens, with the statement (and the expression around it, if any).
        let with = nodes(&syn::parse_quote!({ f(vec![1, 2]) }));
        let without = nodes(&syn::parse_quote!({ f(vec![]) }));
        assert_eq!(with - without, 3);
    }
}
