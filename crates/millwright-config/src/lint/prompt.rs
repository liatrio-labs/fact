//! `MW-S013`: a prompt renders untrusted text without the `untrusted` filter.
//!
//! The check walks the syntax tree of the prompt body and follows untrusted text through
//! assignments, loops, operators, and filters, so `{% set x = item.body %}{{ x }}` is caught as
//! well as `{{ item.body }}`. It does not render anything. The `untrusted` filter, and a filter
//! that turns text into a number, make a value safe to show.
//!
//! The untrusted variables (`docs/specs/0002-agent-files.md`, "The prompt body") are
//! `item.body`, `item.comments`, `handoffs.<id>`, and `review.comments`. `item` and `review`
//! as a whole contain them, so they are untrusted too. Hook and approval templates are not
//! checked: they are written to the project tool, not sent to an agent.

use std::collections::BTreeMap;
use std::ops::Range;

use millwright_diag::codes;
use minijinja::machinery::ast::{CallArg, Expr, Stmt};
use minijinja::machinery::parse;
use minijinja::syntax::SyntaxConfig;

use super::world::{Raised, World};
use crate::policy::facts::Place;

/// The filters that turn text into something that cannot carry an instruction.
const CLEANING_FILTERS: &[&str] = &["untrusted", "length", "count", "int", "float", "bool"];

/// `MW-S013`.
pub(super) fn unmarked_text(world: &World<'_>) -> Vec<Raised> {
    let mut raised = Vec::new();
    for agent in world.agents {
        let source = &agent.source;
        if source.body_is_empty() {
            continue;
        }
        let Some(body) = source.text.get(source.body.clone()) else {
            continue;
        };
        let Ok(tree) = parse(body, &source.path, SyntaxConfig::default()) else {
            continue;
        };
        let mut walk = Walk::default();
        walk.statement(&tree);
        for range in walk.found {
            let at = Place {
                path: source.path.clone(),
                range: range.start + source.body.start..range.end + source.body.start,
            };
            let diagnostic = world
                .finding(
                    &codes::MW_S013,
                    format!(
                        "the prompt of `{}` renders untrusted text without the `untrusted` filter",
                        agent.id
                    ),
                    &at,
                )
                .note("text from a person or from another agent can hold instructions, and the filter marks it as data and neutralizes any delimiter inside it")
                .help("add `| untrusted` where the text is rendered");
            raised.push(Raised {
                rule: &codes::MW_S013,
                agent: Some(agent.id.clone()),
                diagnostic,
            });
        }
    }
    raised
}

#[derive(Default)]
struct Walk {
    found: Vec<Range<usize>>,
    locals: BTreeMap<String, bool>,
    silent: bool,
    captured: bool,
}

impl Walk {
    fn statements(&mut self, statements: &[Stmt<'_>]) {
        for statement in statements {
            self.statement(statement);
        }
    }

    fn statement(&mut self, statement: &Stmt<'_>) {
        match statement {
            Stmt::Template(template) => self.statements(&template.children),
            Stmt::EmitExpr(emit) => {
                if self.tainted(&emit.expr) {
                    self.captured = true;
                    if !self.silent {
                        self.found.push(range_of(&emit.expr));
                    }
                }
            }
            Stmt::ForLoop(for_loop) => {
                let taint = self.tainted(&for_loop.iter);
                let outer = self.locals.clone();
                self.assign(&for_loop.target, taint);
                self.statements(&for_loop.body);
                self.locals.clone_from(&outer);
                self.statements(&for_loop.else_body);
                self.locals = outer;
            }
            Stmt::IfCond(condition) => {
                let before = self.locals.clone();
                self.statements(&condition.true_body);
                let after_true = std::mem::replace(&mut self.locals, before);
                self.statements(&condition.false_body);
                for (name, taint) in after_true {
                    *self.locals.entry(name).or_insert(false) |= taint;
                }
            }
            Stmt::WithBlock(with) => {
                let outer = self.locals.clone();
                for (target, value) in &with.assignments {
                    let taint = self.tainted(value);
                    self.assign(target, taint);
                }
                self.statements(&with.body);
                self.locals = outer;
            }
            Stmt::Set(set) => {
                let taint = self.tainted(&set.expr);
                self.assign(&set.target, taint);
            }
            Stmt::SetBlock(set) => {
                let cleaned = set.filter.as_ref().is_some_and(names_cleaning_filter);
                let taint = self.capture(&set.body) && !cleaned;
                self.assign(&set.target, taint);
            }
            Stmt::AutoEscape(block) => self.statements(&block.body),
            Stmt::FilterBlock(block) => {
                if names_cleaning_filter(&block.filter) {
                    self.capture(&block.body);
                } else {
                    self.statements(&block.body);
                }
            }
            Stmt::Macro(declaration) => self.macro_body(&declaration.args, &declaration.body),
            Stmt::CallBlock(block) => {
                self.macro_body(&block.macro_decl.args, &block.macro_decl.body);
            }
            _ => {}
        }
    }

    /// Walks a body without reporting, and says whether it renders untrusted text. The text
    /// is not shown where it is captured, so it is judged where the capture is shown.
    fn capture(&mut self, body: &[Stmt<'_>]) -> bool {
        let (silent, captured) = (self.silent, self.captured);
        self.silent = true;
        self.captured = false;
        self.statements(body);
        let tainted = self.captured;
        self.silent = silent;
        self.captured = captured;
        tainted
    }

    fn macro_body(&mut self, arguments: &[Expr<'_>], body: &[Stmt<'_>]) {
        for argument in arguments {
            self.assign(argument, false);
        }
        self.statements(body);
    }

    fn assign(&mut self, target: &Expr<'_>, taint: bool) {
        match target {
            Expr::Var(var) => {
                self.locals.insert(var.id.to_owned(), taint);
            }
            Expr::Tuple(tuple) => {
                for item in &tuple.items {
                    self.assign(item, taint);
                }
            }
            Expr::List(list) => {
                for item in &list.items {
                    self.assign(item, taint);
                }
            }
            _ => {}
        }
    }

    fn tainted(&self, expression: &Expr<'_>) -> bool {
        match expression {
            Expr::Var(_) | Expr::GetAttr(_) => self.path_taint(expression),
            Expr::GetItem(item) => {
                if matches!(&item.subscript_expr, Expr::Const(_)) {
                    self.path_taint(expression)
                } else {
                    self.tainted(&item.expr) || self.tainted(&item.subscript_expr)
                }
            }
            Expr::Slice(slice) => self.tainted(&slice.expr),
            Expr::BinOp(binary) => {
                use minijinja::machinery::ast::BinOpKind::{Add, Concat, Mul, ScAnd, ScOr};
                matches!(binary.op, Add | Concat | Mul | ScAnd | ScOr)
                    && (self.tainted(&binary.left) || self.tainted(&binary.right))
            }
            Expr::IfExpr(condition) => {
                self.tainted(&condition.true_expr)
                    || condition
                        .false_expr
                        .as_ref()
                        .is_some_and(|other| self.tainted(other))
            }
            Expr::Filter(filter) => {
                if CLEANING_FILTERS.contains(&filter.name) {
                    return false;
                }
                filter
                    .expr
                    .as_ref()
                    .is_some_and(|inner| self.tainted(inner))
                    || self.any_argument(&filter.args)
            }
            Expr::Call(call) => self.tainted(&call.expr) || self.any_argument(&call.args),
            Expr::List(list) => list.items.iter().any(|item| self.tainted(item)),
            Expr::Tuple(tuple) => tuple.items.iter().any(|item| self.tainted(item)),
            Expr::Map(map) => map.values.iter().any(|item| self.tainted(item)),
            Expr::Const(_) | Expr::UnaryOp(_) | Expr::Compare(_) | Expr::Test(_) => false,
        }
    }

    fn any_argument(&self, arguments: &[CallArg<'_>]) -> bool {
        arguments.iter().any(|argument| match argument {
            CallArg::Pos(value)
            | CallArg::Kwarg(_, value)
            | CallArg::PosSplat(value)
            | CallArg::KwargSplat(value) => self.tainted(value),
        })
    }

    /// The taint of a name with attributes, such as `item.body`.
    fn path_taint(&self, expression: &Expr<'_>) -> bool {
        let Some(path) = path_of(expression) else {
            return match expression {
                Expr::GetAttr(get) => self.tainted(&get.expr),
                Expr::GetItem(get) => self.tainted(&get.expr),
                _ => false,
            };
        };
        let Some((root, rest)) = path.split_first() else {
            return false;
        };
        if let Some(taint) = self.locals.get(*root) {
            return *taint;
        }
        matches!(
            (*root, rest.first().copied()),
            ("handoffs", _)
                | ("item" | "review", None)
                | ("item", Some("body" | "comments"))
                | ("review", Some("comments"))
        )
    }
}

/// The names in a chain of attributes and constant subscripts, `item.body` as `[item, body]`.
fn path_of<'a>(expression: &'a Expr<'a>) -> Option<Vec<&'a str>> {
    match expression {
        Expr::Var(var) => Some(vec![var.id]),
        Expr::GetAttr(get) => {
            let mut path = path_of(&get.expr)?;
            path.push(get.name);
            Some(path)
        }
        Expr::GetItem(get) => {
            let mut path = path_of(&get.expr)?;
            if let Expr::Const(constant) = &get.subscript_expr
                && let Some(name) = constant.value.as_str()
            {
                path.push(name);
                Some(path)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn names_cleaning_filter(expression: &Expr<'_>) -> bool {
    match expression {
        Expr::Filter(filter) => {
            CLEANING_FILTERS.contains(&filter.name)
                || filter.expr.as_ref().is_some_and(names_cleaning_filter)
        }
        _ => false,
    }
}

/// The range of an expression, from its first operand to its end. The span of a filter, a
/// call, or an operator starts at the operator, not at the value it applies to.
fn range_of(expression: &Expr<'_>) -> Range<usize> {
    let span = expression.span();
    let own = span.start_offset as usize..span.end_offset as usize;
    let first = match expression {
        Expr::Filter(filter) => filter.expr.as_ref(),
        Expr::Call(call) => Some(&call.expr),
        Expr::BinOp(binary) => Some(&binary.left),
        Expr::IfExpr(condition) => Some(&condition.true_expr),
        Expr::GetItem(item) => Some(&item.expr),
        _ => None,
    };
    match first {
        Some(inner) => range_of(inner).start.min(own.start)..own.end,
        None => own,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(template: &str) -> Vec<String> {
        let Ok(tree) = parse(template, "test.md", SyntaxConfig::default()) else {
            return Vec::new();
        };
        let mut walk = Walk::default();
        walk.statement(&tree);
        walk.found
            .into_iter()
            .map(|range| template[range].to_owned())
            .collect()
    }

    fn clean(template: &str) {
        let flagged = found(template);
        assert_eq!(flagged, Vec::<String>::new(), "{template}");
    }

    #[test]
    fn a_branch_that_cleans_a_name_does_not_clean_the_other_path() {
        assert_eq!(
            found(
                "{% set x = item.body %}{% if stage.attempt > 1 %}{% set x = 'safe' %}{% endif %}{{ x }}"
            ),
            ["x"]
        );
        assert_eq!(
            found("{% if stage.attempt > 1 %}{% set x = item.body %}{% endif %}{{ x }}"),
            ["x"]
        );
        clean(
            "{% set x = item.body %}{% if stage.attempt > 1 %}{% set x = 'a' %}{% else %}{% set x = 'b' %}{% endif %}{{ x }}",
        );
    }

    #[test]
    fn a_scoped_block_does_not_change_the_name_outside_it() {
        assert_eq!(
            found("{% set x = item.body %}{% with x = 'safe' %}{{ x }}{% endwith %}{{ x }}"),
            ["x"]
        );
        assert_eq!(
            found("{% set x = item.body %}{% for x in [1] %}{{ x }}{% endfor %}{{ x }}"),
            ["x"]
        );
        clean("{% with x = item.body %}{% endwith %}{% set x = 'safe' %}{{ x }}");
    }

    #[test]
    fn the_untrusted_variables_are_flagged() {
        assert_eq!(found("{{ item.body }}"), ["item.body"]);
        assert_eq!(found("{{ item.comments }}"), ["item.comments"]);
        assert_eq!(found("{{ handoffs.planner }}"), ["handoffs.planner"]);
        assert_eq!(found("{{ review.comments }}"), ["review.comments"]);
        assert_eq!(found("{{ item }}"), ["item"]);
    }

    #[test]
    fn trusted_metadata_is_not_flagged() {
        clean("{{ item.title }} {{ item.url }} {{ pr.url }} {{ stage.id }}");
    }

    #[test]
    fn the_filter_cleans_a_value() {
        clean("{{ item.body | untrusted }}");
        clean("{{ item | untrusted }}");
        clean("{{ handoffs.planner | untrusted | trim }}");
        clean("{{ item.comments | length }}");
    }

    #[test]
    fn another_filter_keeps_the_taint() {
        assert_eq!(found("{{ item.body | trim }}"), ["item.body | trim"]);
        assert_eq!(found("{{ item.body | trim | upper }}").len(), 1);
    }

    #[test]
    fn the_taint_follows_assignments_and_loops() {
        assert_eq!(found("{% set x = item.body %}{{ x }}"), ["x"]);
        clean("{% set x = item.body | untrusted %}{{ x }}");
        assert_eq!(
            found("{% for c in item.comments %}{{ c }}{% endfor %}"),
            ["c"]
        );
        assert_eq!(
            found("{% for c in item.comments %}{{ c.body }}{% endfor %}"),
            ["c.body"]
        );
        clean("{% for c in item.comments | untrusted %}{{ c }}{% endfor %}");
    }

    #[test]
    fn the_taint_follows_operators() {
        assert_eq!(found("{{ 'x' ~ item.body }}").len(), 1);
        assert_eq!(found("{{ item.body if stage.id else '' }}").len(), 1);
        assert_eq!(found("{{ item['body'] }}").len(), 1);
        clean("{{ item['title'] }}");
    }

    #[test]
    fn a_block_filter_cleans_its_body() {
        clean("{% filter untrusted %}{{ item.body }}{% endfilter %}");
        assert_eq!(
            found("{% filter upper %}{{ item.body }}{% endfilter %}").len(),
            1
        );
    }

    #[test]
    fn a_captured_block_is_judged_where_it_is_shown() {
        assert_eq!(
            found("{% set x %}{{ item.body }}{% endset %}{{ x }}"),
            ["x"]
        );
        clean("{% set x %}{{ item.body }}{% endset %}{{ x | untrusted }}");
    }

    #[test]
    fn a_comparison_is_a_boolean() {
        clean("{% if item.body == 'x' %}yes{% endif %}");
        clean("{{ item.body is defined }}");
    }
}
