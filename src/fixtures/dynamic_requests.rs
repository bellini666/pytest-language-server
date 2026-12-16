//! Collects fixture names that a file may pass to `request.getfixturevalue` as strings.
//!
//! These names feed unused-fixture detection only. They are not `FixtureUsage`s, so
//! references and rename never touch them.

use super::decorators;
use rustpython_parser::ast::{
    Constant, ExceptHandler, Expr, ExprCall, ExprConstant, Ranged, Stmt, Visitor,
};

/// Returns the sorted, deduplicated identifier-like strings `body` may request as fixtures.
pub(crate) fn collect_dynamic_fixture_requests(body: &[Stmt], content: &str) -> Vec<String> {
    let mut names = Vec::new();
    collect_from_stmts(body, &mut names);

    // The generated `Visitor` consumes nodes, so only statements that mention
    // `getfixturevalue` are cloned; the whole module is cloned only when a call has a
    // computed argument and every string in the file counts.
    let mentions = |stmt: &Stmt| {
        content
            .get(stmt.range().start().to_usize()..stmt.range().end().to_usize())
            .is_some_and(|source| source.contains("getfixturevalue"))
    };
    let mut collector = GetFixtureValueCollector::default();
    for stmt in body.iter().filter(|stmt| mentions(stmt)) {
        collector.visit_stmt(stmt.clone());
    }
    names.extend(collector.literal_args);
    if collector.has_computed_arg {
        let mut all_strings = GetFixtureValueCollector::default();
        for stmt in body {
            all_strings.visit_stmt(stmt.clone());
        }
        names.extend(all_strings.all_strings);
    }

    names.retain(|name| decorators::is_plain_identifier(name));
    names.sort_unstable();
    names.dedup();
    names
}

fn collect_from_stmts(body: &[Stmt], names: &mut Vec<String>) {
    for stmt in body {
        let (decorator_list, bodies): (&[Expr], Vec<&[Stmt]>) = match stmt {
            Stmt::FunctionDef(f) => (&f.decorator_list, vec![&f.body]),
            Stmt::AsyncFunctionDef(f) => (&f.decorator_list, vec![&f.body]),
            Stmt::ClassDef(c) => (&c.decorator_list, vec![&c.body]),
            Stmt::Assign(assign) if assign.targets.iter().any(is_pytestmark) => {
                collect_from_mark(&assign.value, names);
                continue;
            }
            Stmt::AnnAssign(assign) if is_pytestmark(&assign.target) => {
                if let Some(value) = &assign.value {
                    collect_from_mark(value, names);
                }
                continue;
            }
            Stmt::If(s) => (&[], vec![&s.body, &s.orelse]),
            Stmt::For(s) => (&[], vec![&s.body, &s.orelse]),
            Stmt::AsyncFor(s) => (&[], vec![&s.body, &s.orelse]),
            Stmt::While(s) => (&[], vec![&s.body, &s.orelse]),
            Stmt::With(s) => (&[], vec![&s.body]),
            Stmt::AsyncWith(s) => (&[], vec![&s.body]),
            Stmt::Match(s) => (&[], s.cases.iter().map(|c| c.body.as_slice()).collect()),
            Stmt::Try(s) => (
                &[],
                try_bodies(&s.body, &s.handlers, &s.orelse, &s.finalbody),
            ),
            Stmt::TryStar(s) => (
                &[],
                try_bodies(&s.body, &s.handlers, &s.orelse, &s.finalbody),
            ),
            _ => continue,
        };

        decorator_list
            .iter()
            .for_each(|d| collect_from_mark(d, names));
        bodies
            .into_iter()
            .for_each(|inner| collect_from_stmts(inner, names));
    }
}

fn is_pytestmark(target: &Expr) -> bool {
    matches!(target, Expr::Name(n) if n.id.as_str() == "pytestmark")
}

fn try_bodies<'a>(
    body: &'a [Stmt],
    handlers: &'a [ExceptHandler],
    orelse: &'a [Stmt],
    finalbody: &'a [Stmt],
) -> Vec<&'a [Stmt]> {
    let mut bodies = vec![body, orelse, finalbody];
    bodies.extend(
        handlers
            .iter()
            .map(|ExceptHandler::ExceptHandler(h)| h.body.as_slice()),
    );
    bodies
}

/// Collects strings from a decorator or a `pytestmark` value.
///
/// For `parametrize` only the argvalues count (the argnames are parameters, not requests),
/// and for `@pytest.fixture` only `params` (its `name=` is the fixture's own name).
fn collect_from_mark(expr: &Expr, names: &mut Vec<String>) {
    match expr {
        Expr::List(list) => list.elts.iter().for_each(|e| collect_from_mark(e, names)),
        Expr::Tuple(tuple) => tuple.elts.iter().for_each(|e| collect_from_mark(e, names)),
        Expr::Call(call) if decorators::is_usefixtures_decorator(&call.func) => {}
        Expr::Call(call) if decorators::is_parametrize_decorator(&call.func) => {
            call.args
                .get(1)
                .into_iter()
                .chain(keyword_values(call, "argvalues"))
                .for_each(|v| collect_literal_strings(v, names));
        }
        Expr::Call(call) if decorators::is_fixture_decorator(&call.func) => {
            keyword_values(call, "params").for_each(|v| collect_literal_strings(v, names));
        }
        Expr::Call(_) => collect_literal_strings(expr, names),
        _ => {}
    }
}

fn keyword_values<'a>(call: &'a ExprCall, name: &'a str) -> impl Iterator<Item = &'a Expr> {
    call.keywords
        .iter()
        .filter(move |kw| kw.arg.as_ref().is_some_and(|a| a.as_str() == name))
        .map(|kw| &kw.value)
}

/// Collects string constants nested in literal containers and call arguments, such as
/// `pytest.param("name", id="x")` or `("name", Fraction(1, 2))`. Keyword arguments that
/// only label a test (`id`, `ids`, `reason`, `marks`) are skipped.
fn collect_literal_strings(expr: &Expr, names: &mut Vec<String>) {
    match expr {
        Expr::Constant(c) => {
            if let Constant::Str(s) = &c.value {
                names.push(s.clone());
            }
        }
        Expr::Tuple(t) => t
            .elts
            .iter()
            .for_each(|e| collect_literal_strings(e, names)),
        Expr::List(l) => l
            .elts
            .iter()
            .for_each(|e| collect_literal_strings(e, names)),
        Expr::Set(s) => s
            .elts
            .iter()
            .for_each(|e| collect_literal_strings(e, names)),
        Expr::Dict(d) => {
            d.keys
                .iter()
                .flatten()
                .chain(&d.values)
                .for_each(|e| collect_literal_strings(e, names));
        }
        Expr::Call(call) => {
            call.args
                .iter()
                .for_each(|a| collect_literal_strings(a, names));
            call.keywords
                .iter()
                .filter(|kw| {
                    !kw.arg
                        .as_ref()
                        .is_some_and(|a| matches!(a.as_str(), "id" | "ids" | "reason" | "marks"))
                })
                .for_each(|kw| collect_literal_strings(&kw.value, names));
        }
        Expr::Starred(s) => collect_literal_strings(&s.value, names),
        _ => {}
    }
}

#[derive(Default)]
struct GetFixtureValueCollector {
    literal_args: Vec<String>,
    all_strings: Vec<String>,
    has_computed_arg: bool,
}

impl Visitor for GetFixtureValueCollector {
    fn visit_expr_call(&mut self, node: ExprCall) {
        let is_getfixturevalue = match node.func.as_ref() {
            Expr::Attribute(attr) => attr.attr.as_str() == "getfixturevalue",
            Expr::Name(name) => name.id.as_str() == "getfixturevalue",
            _ => false,
        };
        if is_getfixturevalue {
            let arg = node
                .args
                .first()
                .or_else(|| keyword_values(&node, "argname").next());
            match arg {
                Some(Expr::Constant(ExprConstant {
                    value: Constant::Str(s),
                    ..
                })) => self.literal_args.push(s.clone()),
                Some(_) => self.has_computed_arg = true,
                None => {}
            }
        }
        self.generic_visit_expr_call(node);
    }

    fn visit_expr_constant(&mut self, node: ExprConstant) {
        if let Constant::Str(s) = node.value {
            self.all_strings.push(s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustpython_parser::{parse, Mode};

    fn collect(source: &str) -> Vec<String> {
        let parsed = parse(source, Mode::Module, "").unwrap();
        let rustpython_parser::ast::Mod::Module(module) = parsed else {
            unreachable!()
        };
        collect_dynamic_fixture_requests(&module.body, source)
    }

    #[test]
    fn parametrize_argvalues_at_any_position_and_in_pytest_param() {
        let names = collect(
            r#"
import pytest

@pytest.mark.parametrize("kind, payload", [
    ("first_fx", 1),
    (2, "second_fx"),
    pytest.param("third_fx", id="third"),
])
def test_x(kind, payload): ...
"#,
        );
        assert_eq!(names, ["first_fx", "second_fx", "third_fx"]);
    }

    #[test]
    fn parametrize_argnames_are_not_requests() {
        let names = collect(
            r#"
import pytest

@pytest.mark.parametrize(argnames="value", argvalues=["value_fx"])
def test_x(value): ...
"#,
        );
        assert_eq!(names, ["value_fx"]);
    }

    #[test]
    fn pytestmark_and_class_decorators() {
        let names = collect(
            r#"
import pytest

pytestmark = [pytest.mark.parametrize("a", ["module_fx"])]

@pytest.mark.parametrize("b", ["class_fx"])
class TestThing:
    @pytest.mark.parametrize("c", ["method_fx"])
    def test_x(self, a, b, c): ...
"#,
        );
        assert_eq!(names, ["class_fx", "method_fx", "module_fx"]);
    }

    #[test]
    fn fixture_params_count_but_fixture_name_and_scope_do_not() {
        let names = collect(
            r#"
import pytest

@pytest.fixture(name="renamed", scope="module", params=["param_fx"])
def _impl(request):
    return request.getfixturevalue(request.param)
"#,
        );
        assert!(names.contains(&"param_fx".to_string()));
        assert!(!names.contains(&"renamed".to_string()));
        assert!(!names.contains(&"module".to_string()));
    }

    #[test]
    fn usefixtures_strings_are_left_to_usages() {
        let names = collect(
            r#"
import pytest

@pytest.mark.usefixtures("db")
def test_x(): ...
"#,
        );
        assert!(names.is_empty());
    }

    #[test]
    fn non_identifier_strings_are_dropped() {
        let names = collect(
            r#"
import pytest

@pytest.mark.parametrize("a", ["has space", "2fx", "ok_fx"])
def test_x(a): ...
"#,
        );
        assert_eq!(names, ["ok_fx"]);
    }

    #[test]
    fn labelling_keywords_and_extra_parametrize_positionals_are_skipped() {
        let names = collect(
            r#"
import pytest

@pytest.mark.skipif(True, reason="skipped_label")
@pytest.mark.parametrize("a", ["value_fx"], False, ["ids_label"])
def test_x(a): ...
"#,
        );
        assert_eq!(names, ["value_fx"]);
    }

    #[test]
    fn nested_compound_statements_and_annotated_pytestmark() {
        let names = collect(
            r#"
import pytest

pytestmark: list = [pytest.mark.parametrize("a", ["annotated_fx"])]

for kind in KINDS:
    @pytest.mark.parametrize("b", ["loop_fx"])
    def test_loop(b): ...

match MODE:
    case "x":
        @pytest.mark.parametrize("c", ["match_fx"])
        def test_match(c): ...

try:
    pass
except ImportError:
    @pytest.mark.parametrize("d", ["handler_fx"])
    def test_handler(d): ...
"#,
        );
        assert_eq!(names, ["annotated_fx", "handler_fx", "loop_fx", "match_fx"]);
    }
}
