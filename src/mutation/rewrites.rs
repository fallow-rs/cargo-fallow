//! Finds the mutants of the operators that are not type-safe by construction.
//!
//! `a + b` can be a type with no `Sub`, a replaced body can have the wrong
//! type, and a deleted arm can leave a match without an arm for a value. Each
//! mutant outside a constant context also gets a schema form, unless a switch
//! changes the code around it (see [`switch_form`]). Such a mutant goes into the schema, and the removal loop moves it to a rebuild when it
//! breaks the build. In a rebuild, a mutant that does not compile gets the
//! status `compile_error`.

use std::collections::BTreeMap;
use std::ops::Range;

use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{AstNode, Direction, SourceFile, SyntaxKind, SyntaxNode, SyntaxToken};

use crate::mutation::equivalent::{self, Reason};
use crate::mutation::id::{IdInput, mutant_id};
use crate::mutation::operand_types::Types;
use crate::mutation::schema::PROBE_PREFIX;
use crate::mutation::sites::{
    Group, Mutant, OffsetMap, Shape, Site, attr_context, grouping, has_chain_let,
    in_constant_context, item_of, range_of, scope_of,
};
use crate::mutation::switch_form::{self, SwitchForm};
use crate::parse::{Edition, ParseOutcome, with_parsed};

/// Where a probe build puts its undefined name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeSpot {
    /// Around an expression, as `({ name; expr })`.
    Wrap(Range<usize>),
    /// Around the body of a match arm, as `{ name; expr }`. The arm of a block needs
    /// no comma, and parentheses around the block would then be a syntax error.
    ArmBody(Range<usize>),
    /// Around a shorthand struct field `x`, as `x: ({ name; x })`.
    ShorthandField(Range<usize>),
    /// At the start of a block, after this offset.
    AfterBrace(usize),
}

/// One mutant of these operators: one splice of the original text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewrite {
    /// The stable id.
    pub id: u64,
    /// The operator name of the report.
    pub operator: &'static str,
    /// The byte range of the original text that the mutant replaces.
    pub range: Range<usize>,
    /// The new text of the range.
    pub replacement: String,
    /// The parentheses and the expression that needs them in a rebuild.
    pub group: Option<(Group, Range<usize>)>,
    /// The items around the mutant, as [`item_of`] gives them.
    pub item: String,
    /// True when a `cfg` attribute other than `cfg(test)` is on an enclosing item.
    pub under_cfg: bool,
    /// True when the mutant is in a constant context.
    pub constant: bool,
    /// The place of the probe.
    pub probe: ProbeSpot,
    /// The schema site of the mutant, or `None` when the mutant needs a rebuild.
    pub schema: Option<SchemaForm>,
    /// Why the mutant cannot change a result, when the syntax proves it.
    pub equivalent: Option<Reason>,
}

/// The place of a rebuild mutant in the schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaForm {
    /// The original range of the switch.
    pub range: Range<usize>,
    /// The shape of the switch.
    pub shape: Shape,
    /// The parts of the switch that keep the code around it the same.
    pub form: SwitchForm,
}

/// The result of the walk over one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileRewrites {
    /// The mutants, in the order of their ranges.
    pub rewrites: Vec<Rewrite>,
    /// The functions with a return type that has no known replacement.
    pub unknown_return_types: u32,
}

/// Finds the mutants of one file.
pub fn find_rewrites(
    source: &str,
    edition: Edition,
    file_key: &str,
) -> Result<FileRewrites, ParseOutcome> {
    let offsets = OffsetMap::new(source);
    with_parsed(source, edition, |file, text| {
        let mut walk = Walk {
            offsets: &offsets,
            edition,
            types: Types::new(file.syntax()),
            text,
            file_key,
            occurrences: BTreeMap::new(),
            constant: false,
            found: FileRewrites::default(),
        };
        walk.file(file);
        walk.found.rewrites.sort_by_key(|r| r.range.start);
        walk.found
    })
}

struct Walk<'a> {
    types: Types,
    edition: Edition,
    offsets: &'a OffsetMap,
    text: &'a str,
    file_key: &'a str,
    occurrences: BTreeMap<(String, &'static str), u32>,
    constant: bool,
    found: FileRewrites,
}

/// The parts of one new mutant, in normalized offsets.
struct Part<'a> {
    site: &'a SyntaxNode,
    operator: &'static str,
    range: Range<usize>,
    replacement: String,
    under_cfg: bool,
    probe: ProbeSpot,
    /// The place of the switch, in normalized offsets.
    schema: Option<SchemaForm>,
    equivalent: Option<Reason>,
}

impl Walk<'_> {
    fn file(&mut self, file: &SourceFile) {
        for node in file.syntax().descendants() {
            let Some(under_cfg) = allowed(&node) else {
                continue;
            };
            self.constant = in_constant_context(&node);
            if let Some(binary) = ast::BinExpr::cast(node.clone()) {
                self.binary(&binary, under_cfg);
            } else if let Some(prefix) = ast::PrefixExpr::cast(node.clone()) {
                self.prefix(&prefix, under_cfg);
            } else if let Some(function) = ast::Fn::cast(node.clone()) {
                self.function(&function, under_cfg);
            } else if let Some(matched) = ast::MatchExpr::cast(node.clone()) {
                self.match_arms(&matched, under_cfg);
            } else if let Some(record) = ast::RecordExpr::cast(node) {
                self.struct_fields(&record);
            }
        }
    }

    fn binary(&mut self, binary: &ast::BinExpr, under_cfg: bool) {
        let Some(token) = binary.op_token() else {
            return;
        };
        let Some(swaps) = arithmetic_swaps(token.kind()) else {
            return;
        };
        let form = switch_form::binary(binary, &self.types, self.edition);
        for &replacement in swaps {
            let operator = token_range(&token);
            // `a as u32 << b` does not parse, so the mutant puts the left
            // operand in parentheses. The splice then starts at that operand.
            let cast = binary
                .lhs()
                .filter(|lhs| replacement == "<<" && ends_with_cast(lhs));
            let (range, text) = match &cast {
                Some(lhs) => {
                    let left = range_of(lhs.syntax());
                    let inner = self.text.get(left.clone()).unwrap_or_default();
                    let between = self.text.get(left.end..operator.start).unwrap_or_default();
                    let between = if between.is_empty() { " " } else { between };
                    (
                        left.start..operator.end,
                        format!("({inner}){between}{replacement}"),
                    )
                }
                None => (operator, replacement.to_owned()),
            };
            self.push(Part {
                site: binary.syntax(),
                operator: "arithmetic-operator",
                range: range.clone(),
                replacement: text,
                under_cfg,
                probe: ProbeSpot::Wrap(range_of(binary.syntax())),
                schema: form.clone().map(|form| SchemaForm {
                    range: range_of(binary.syntax()),
                    shape: splice(&range),
                    form,
                }),
                equivalent: equivalent::arithmetic(binary, replacement, &self.types),
            });
        }
    }

    fn prefix(&mut self, prefix: &ast::PrefixExpr, under_cfg: bool) {
        let Some(token) = prefix.op_token() else {
            return;
        };
        if !matches!(token.kind(), SyntaxKind::BANG | SyntaxKind::MINUS) {
            return;
        }
        // The schema tier negates a condition, and `!(!a)` is the same mutant.
        let is_condition = prefix.syntax().parent().is_some_and(|parent| {
            matches!(parent.kind(), SyntaxKind::IF_EXPR | SyntaxKind::WHILE_EXPR)
        });
        if is_condition && token.kind() == SyntaxKind::BANG {
            return;
        }
        self.push(Part {
            site: prefix.syntax(),
            operator: "unary-operator",
            range: token_range(&token),
            replacement: String::new(),
            under_cfg,
            probe: ProbeSpot::Wrap(range_of(prefix.syntax())),
            schema: switch_form::prefix(prefix, &self.types, self.edition).map(|form| SchemaForm {
                range: range_of(prefix.syntax()),
                shape: splice(&token_range(&token)),
                form,
            }),
            equivalent: equivalent::unary(prefix),
        });
    }

    fn function(&mut self, function: &ast::Fn, under_cfg: bool) {
        // A body of an unsafe function can hold invariants that a new return
        // value breaks, and that is undefined behavior and not a test result.
        if function.unsafe_token().is_some() {
            return;
        }
        let Some(body) = function.body() else {
            return;
        };
        let ret_ty = function.ret_type().and_then(|ret| ret.ty());
        let return_type = ret_ty.as_ref().map_or_else(String::new, type_text);
        let Some(values) = return_values(&return_type) else {
            self.found.unknown_return_types += 1;
            return;
        };
        let own_default = is_own_default(function);
        let values: Vec<String> = values
            .into_iter()
            .filter(|value| !(own_default && value.contains("Default::default()")))
            .collect();
        if own_default && values.is_empty() {
            self.found.unknown_return_types += 1;
            return;
        }
        let range = range_of(body.syntax());
        // An opaque type is one concrete type, and the arms of a switch have two
        // types, so such a mutant is only a rebuild.
        let has_impl_trait = ret_ty.as_ref().is_some_and(|ty| {
            ty.syntax()
                .descendants()
                .any(|node| node.kind() == SyntaxKind::IMPL_TRAIT_TYPE)
        });
        let schema = (!has_impl_trait).then(|| SchemaForm {
            range: range.clone(),
            shape: Shape::Block,
            form: SwitchForm::default(),
        });
        let body_text = self.text.get(range.clone()).unwrap_or_default();
        let inner = body_text
            .trim_start_matches('{')
            .trim_end_matches('}')
            .trim();
        for value in &values {
            let is_same = inner == value || (value == "()" && inner.is_empty());
            self.push(Part {
                site: function.syntax(),
                operator: "return-value",
                range: range.clone(),
                replacement: format!("{{ {value} }}"),
                under_cfg,
                probe: ProbeSpot::AfterBrace(range.start + 1),
                schema: schema.clone(),
                equivalent: is_same.then_some(Reason::SameValue),
            });
        }
    }

    /// Replaces each guard, in each match: the compiler does not count a guard
    /// for exhaustiveness, so a constant guard compiles in each match. Deletes
    /// each arm of a match that has a catch-all arm. Without that arm a deleted
    /// arm does not compile, so the rebuild would only cost time.
    fn match_arms(&mut self, matched: &ast::MatchExpr, under_cfg: bool) {
        let Some(list) = matched.match_arm_list() else {
            return;
        };
        let arms: Vec<ast::MatchArm> = list.arms().collect();
        for arm in &arms {
            self.match_guard(arm, under_cfg);
        }
        if !arms.iter().any(is_catch_all) {
            return;
        }
        for (arm, equivalent) in arms.iter().zip(equivalent::deleted_arms(&arms)) {
            if is_catch_all(arm) {
                continue;
            }
            let Some(expr) = arm.expr() else {
                continue;
            };
            self.push(Part {
                site: arm.syntax(),
                operator: "deleted-match-arm",
                range: range_of(arm.syntax()),
                replacement: String::new(),
                under_cfg,
                probe: ProbeSpot::ArmBody(range_of(expr.syntax())),
                schema: arm_guard_form(arm),
                equivalent,
            });
        }
    }

    /// Replaces the guard of an arm with each constant. A guard with `let` has
    /// bindings that the arm needs, so it stays.
    fn match_guard(&mut self, arm: &ast::MatchArm, under_cfg: bool) {
        let Some(condition) = arm.guard().and_then(|guard| guard.condition()) else {
            return;
        };
        let Some(expr) = arm.expr() else {
            return;
        };
        if has_chain_let(&condition) {
            return;
        }
        for replacement in ["true", "false"] {
            self.push(Part {
                site: condition.syntax(),
                operator: "match-guard",
                range: range_of(condition.syntax()),
                replacement: replacement.to_owned(),
                under_cfg,
                probe: ProbeSpot::ArmBody(range_of(expr.syntax())),
                schema: Some(SchemaForm {
                    range: range_of(condition.syntax()),
                    shape: splice(&range_of(condition.syntax())),
                    form: SwitchForm::default(),
                }),
                equivalent: equivalent::guard(&condition, replacement),
            });
        }
    }

    /// Deletes each field of a struct expression with a base, as in
    /// `S { a: 1, ..base }`: the field then takes the value of the base. Without a
    /// base a deleted field does not compile. A switch cannot remove a field, so
    /// the mutant is only a rebuild, and its probe stays inside the field.
    fn struct_fields(&mut self, record: &ast::RecordExpr) {
        let Some(list) = record.record_expr_field_list() else {
            return;
        };
        if list.spread().is_none() {
            return;
        }
        for field in list.fields() {
            let Some(field_cfg) = attr_context(field.syntax()) else {
                continue;
            };
            let Some(expr) = field.expr() else {
                continue;
            };
            let expr_range = range_of(expr.syntax());
            let probe = if field.colon_token().is_some() {
                ProbeSpot::Wrap(expr_range)
            } else {
                ProbeSpot::ShorthandField(expr_range)
            };
            let range = range_of(field.syntax());
            let end = field
                .syntax()
                .siblings_with_tokens(Direction::Next)
                .skip(1)
                .find(|element| !element.kind().is_trivia())
                .filter(|element| element.kind() == SyntaxKind::COMMA)
                .map_or(range.end, |comma| usize::from(comma.text_range().end()));
            self.push(Part {
                site: field.syntax(),
                operator: "deleted-struct-field",
                range: range.start..end,
                replacement: String::new(),
                under_cfg: field_cfg,
                probe,
                schema: None,
                equivalent: None,
            });
        }
    }

    fn push(&mut self, part: Part<'_>) {
        let site_text = self
            .text
            .get(range_of(part.site))
            .unwrap_or_default()
            .to_owned();
        // A site can have some mutants, so the count is per site and operator,
        // and each replacement of the site uses the count of the site.
        let scope = scope_of(part.site);
        let key = (
            format!("{scope}\0{site_text}\0{}", part.replacement),
            part.operator,
        );
        let occurrence = self.occurrences.entry(key).or_default();
        let id = mutant_id(IdInput {
            file: self.file_key,
            scope: &scope,
            site_text: &site_text,
            occurrence: *occurrence,
            operator: part.operator,
            replacement: &part.replacement,
        });
        *occurrence += 1;
        let map = |range: Range<usize>| {
            self.offsets.original(range.start)..self.offsets.original(range.end)
        };
        let probe = match part.probe {
            ProbeSpot::Wrap(range) => ProbeSpot::Wrap(map(range)),
            ProbeSpot::ArmBody(range) => ProbeSpot::ArmBody(map(range)),
            ProbeSpot::ShorthandField(range) => ProbeSpot::ShorthandField(map(range)),
            ProbeSpot::AfterBrace(offset) => ProbeSpot::AfterBrace(self.offsets.original(offset)),
        };
        // A switch reads a runtime value, and a constant context cannot.
        let schema =
            part.schema
                .filter(|_| !self.constant)
                .map(|SchemaForm { range, shape, form }| {
                    let at = |offset: usize| self.offsets.original(offset);
                    SchemaForm {
                        range: map(range),
                        shape: match shape {
                            Shape::Splice { start, end } => Shape::Splice {
                                start: at(start),
                                end: at(end),
                            },
                            Shape::ArmGuard { pattern_end, guard } => Shape::ArmGuard {
                                pattern_end: at(pattern_end),
                                guard: guard.map(|(start, end)| (at(start), at(end))),
                            },
                            other => other,
                        },
                        form: form.map_offsets(at),
                    }
                });
        self.found.rewrites.push(Rewrite {
            id,
            operator: part.operator,
            range: map(part.range),
            group: grouping(part.site, &part.replacement)
                .map(|group| (group, map(range_of(part.site)))),
            replacement: part.replacement,
            item: item_of(part.site),
            under_cfg: part.under_cfg,
            constant: self.constant,
            probe,
            schema,
            equivalent: part.equivalent,
        });
    }
}

/// The `under_cfg` flag of a node that can hold a mutant, or `None` for a node
/// where a mutant has no use: tests, attributes, patterns and types.
fn allowed(node: &SyntaxNode) -> Option<bool> {
    let blocked = node.ancestors().any(|ancestor| {
        let kind = ancestor.kind();
        ast::Pat::can_cast(kind)
            || ast::Type::can_cast(kind)
            || matches!(
                kind,
                SyntaxKind::ATTR | SyntaxKind::CONST_ARG | SyntaxKind::CONST_PARAM
            )
    });
    if blocked {
        return None;
    }
    attr_context(node)
}

const fn splice(range: &Range<usize>) -> Shape {
    Shape::Splice {
        start: range.start,
        end: range.end,
    }
}

/// The schema form of a deleted arm: a new guard after the pattern. A guard with
/// `let` has bindings, and the new guard cannot join it.
fn arm_guard_form(arm: &ast::MatchArm) -> Option<SchemaForm> {
    let pattern = arm.pat()?;
    let guard = match arm.guard() {
        Some(guard) => {
            let condition = guard.condition()?;
            if has_chain_let(&condition) {
                return None;
            }
            let range = range_of(condition.syntax());
            Some((range.start, range.end))
        }
        None => None,
    };
    Some(SchemaForm {
        range: range_of(arm.syntax()),
        shape: Shape::ArmGuard {
            pattern_end: range_of(pattern.syntax()).end,
            guard,
        },
        form: SwitchForm::default(),
    })
}

fn token_range(token: &SyntaxToken) -> Range<usize> {
    let range = token.text_range();
    usize::from(range.start())..usize::from(range.end())
}

/// True when the text of `expr` ends with the type of a cast, as in `a as u32`
/// and `a * b as u32`. After such a text, `<<` starts generic arguments.
fn ends_with_cast(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::CastExpr(_) => true,
        ast::Expr::BinExpr(binary) => binary.rhs().is_some_and(|rhs| ends_with_cast(&rhs)),
        _ => false,
    }
}

/// The replacements of an arithmetic or bitwise operator. A test can kill one and
/// miss the other. `|` has no `^`, because the two are equal for separate bits.
const fn arithmetic_swaps(kind: SyntaxKind) -> Option<&'static [&'static str]> {
    Some(match kind {
        SyntaxKind::PLUS => &["-", "*"],
        SyntaxKind::MINUS => &["+", "/"],
        SyntaxKind::STAR | SyntaxKind::PERCENT => &["/", "+"],
        SyntaxKind::SLASH => &["*", "%"],
        SyntaxKind::AMP => &["|", "^"],
        SyntaxKind::PIPE => &["&"],
        SyntaxKind::CARET => &["&", "|"],
        SyntaxKind::SHL => &[">>"],
        SyntaxKind::SHR => &["<<"],
        SyntaxKind::PLUSEQ => &["-=", "*="],
        SyntaxKind::MINUSEQ => &["+=", "/="],
        SyntaxKind::STAREQ | SyntaxKind::PERCENTEQ => &["/=", "+="],
        SyntaxKind::SLASHEQ => &["*=", "%="],
        SyntaxKind::AMPEQ => &["|="],
        SyntaxKind::PIPEEQ => &["&="],
        SyntaxKind::CARETEQ => &["&=", "|="],
        SyntaxKind::SHLEQ => &[">>="],
        SyntaxKind::SHREQ => &["<<="],
        _ => return None,
    })
}

/// The most replacement bodies of one return type.
const MAX_RETURN_VALUES: usize = 8;

/// The replacement bodies of a normalized return type from `type_text`, or
/// `None` when the type has no known value. The text `` is a function with no
/// return type.
///
/// A type with no entry gets `Default::default()`. That does not compile for each
/// type, but the schema build finds most of these mutants at the same time. A raw
/// pointer or a trait object has no such value, so it stays out. A reference uses
/// a leaked `Vec` or `Box`, an array repeats each element value, and
/// `impl Iterator` uses an empty or one-item iterator.
fn return_values(ty: &str) -> Option<Vec<String>> {
    let plain = |values: &[&str]| Some(values.iter().map(|&value| value.to_owned()).collect());
    match ty {
        "" | "()" => plain(&["()"]),
        "bool" => plain(&["true", "false"]),
        "u8" | "u16" | "u32" | "u64" | "u128" | "usize" => plain(&["0", "1"]),
        "i8" | "i16" | "i32" | "i64" | "i128" | "isize" => plain(&["0", "1", "-1"]),
        "f32" | "f64" => plain(&["0.0", "1.0", "-1.0"]),
        "String" => plain(&["String::new()", "\"xyzzy\".into()"]),
        _ if ty.starts_with('&') => reference_values(ty),
        _ if ty.starts_with('(') => tuple_values(ty),
        _ if ty.starts_with('[') => array_values(ty),
        _ if strip_keyword(ty, "impl").is_some() => iterator_values(ty),
        _ => generic_return_values(ty),
    }
}

/// The text of a type with no whitespace, but with one space between two words,
/// so that `&'a mut T` and `impl Iterator` keep their words apart.
fn type_text(ty: &ast::Type) -> String {
    let mut text = String::new();
    for token in ty
        .syntax()
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| !token.kind().is_trivia())
    {
        if text.ends_with(is_word) && token.text().starts_with(is_word) {
            text.push(' ');
        }
        text.push_str(token.text());
    }
    text
}

/// True for a character of a word: of a keyword, a name or a lifetime.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Strips a leading keyword when a word character does not follow it.
fn strip_keyword<'a>(text: &'a str, keyword: &str) -> Option<&'a str> {
    let after = text.strip_prefix(keyword)?;
    (!after.starts_with(is_word)).then(|| after.trim_start())
}

/// The values of a reference, which a function can return only when they live
/// long enough: a leaked `Vec` for a slice and a leaked `Box` for each other type.
fn reference_values(ty: &str) -> Option<Vec<String>> {
    let rest = ty.strip_prefix('&')?;
    let rest = rest.strip_prefix('\'').map_or(rest, |lifetime| {
        lifetime.trim_start_matches(is_word).trim_start()
    });
    let (mutable, referent) = match strip_keyword(rest, "mut") {
        Some(after) => (true, after),
        None => (false, rest),
    };
    if referent == "str" {
        return (!mutable).then(|| vec!["\"\"".to_owned(), "\"xyzzy\"".to_owned()]);
    }
    let slice = referent
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .filter(|inner| split_top(inner, ';').is_some_and(|parts| parts.len() == 1));
    if let Some(element) = slice {
        let values = return_values(element).unwrap_or_default();
        return Some(wrapped(
            "Vec::leak(Vec::new())",
            &values,
            "Vec::leak(vec![",
            "])",
        ));
    }
    let values = return_values(referent)?;
    Some(wrapped("", &values, "Box::leak(Box::new(", "))"))
}

/// The values of an array: each value of its element, repeated.
fn array_values(ty: &str) -> Option<Vec<String>> {
    let inner = ty.strip_prefix('[')?.strip_suffix(']')?;
    let [element, length] = split_top(inner, ';')?[..] else {
        return None;
    };
    let values = return_values(element)?;
    Some(wrapped("", &values, "[", &format!("; {length}]")))
}

/// The values of `impl Iterator<Item = T>`: an empty iterator, and one with each
/// value of `T`. Another opaque type has no value.
fn iterator_values(ty: &str) -> Option<Vec<String>> {
    let bounds = split_top(strip_keyword(ty, "impl")?, '+')?;
    let item = bounds.iter().find_map(|bound| {
        let bound = bound
            .strip_prefix('(')
            .and_then(|inner| inner.strip_suffix(')'))
            .unwrap_or(bound);
        let (head, args) = bound.split_once('<')?;
        if head.rsplit("::").next() != Some("Iterator") {
            return None;
        }
        let args = split_type_list(args.strip_suffix('>')?)?;
        args.first()?.strip_prefix("Item=")
    })?;
    let values = return_values(item).unwrap_or_default();
    Some(wrapped(
        "::std::iter::empty()",
        &values,
        "::std::iter::once(",
        ")",
    ))
}

/// The values of a tuple: each mix of the values of its parts.
fn tuple_values(ty: &str) -> Option<Vec<String>> {
    let inner = ty.strip_prefix('(')?.strip_suffix(')')?;
    let parts = split_type_list(inner)?;
    // A parenthesized type `(T)` has no trailing comma; a 1-tuple `(T,)` does.
    if parts.len() == 1 && !inner.ends_with(',') {
        return return_values(parts[0]);
    }
    let mut mixes = vec![Vec::new()];
    for part in &parts {
        let values = return_values(part)?;
        mixes = mixes
            .iter()
            .flat_map(|mix: &Vec<String>| {
                values.iter().map(move |value| {
                    let mut next = mix.clone();
                    next.push(value.clone());
                    next
                })
            })
            .take(MAX_RETURN_VALUES)
            .collect();
    }
    let trailing = if parts.len() == 1 { "," } else { "" };
    Some(
        mixes
            .into_iter()
            .map(|mix| format!("({}{trailing})", mix.join(", ")))
            .collect(),
    )
}

fn generic_return_values(ty: &str) -> Option<Vec<String>> {
    if has_no_default(ty) {
        return None;
    }
    let default = || Some(vec!["Default::default()".to_owned()]);
    let Some((head, args)) = ty.split_once('<') else {
        // An alias such as `fmt::Result` has its error type in the alias.
        return Some(match ty.rsplit("::").next().unwrap_or(ty) {
            "Result" => vec!["Ok(Default::default())".to_owned()],
            _ => vec!["Default::default()".to_owned()],
        });
    };
    let args = args.strip_suffix('>')?;
    let wrap = |open: &str, close: &str, first: &str| -> Option<Vec<String>> {
        let inner = split_type_list(args)?;
        let values = return_values(inner.first()?)?;
        Some(wrapped(first, &values, open, close))
    };
    match head.rsplit("::").next().unwrap_or(head) {
        "Option" => wrap("Some(", ")", "None").or_else(|| Some(vec!["None".to_owned()])),
        "Result" => wrap("Ok(", ")", ""),
        "Vec" => wrap("vec![", "]", "Vec::new()").or_else(|| Some(vec!["Vec::new()".to_owned()])),
        "Box" => wrap("Box::new(", ")", ""),
        "Rc" | "Arc" => wrap(&format!("{head}::new("), ")", ""),
        _ => default(),
    }
}

/// `first` unless it is empty, then each value between `open` and `close`, at most
/// `MAX_RETURN_VALUES` of them.
fn wrapped(first: &str, values: &[String], open: &str, close: &str) -> Vec<String> {
    (!first.is_empty())
        .then(|| first.to_owned())
        .into_iter()
        .chain(values.iter().map(|value| format!("{open}{value}{close}")))
        .take(MAX_RETURN_VALUES)
        .collect()
}

/// True for a type that `Default::default()` cannot give.
fn has_no_default(ty: &str) -> bool {
    ty.starts_with('&')
        || ty.starts_with('*')
        || ty.starts_with('!')
        || strip_keyword(ty, "impl").is_some()
        || strip_keyword(ty, "dyn").is_some()
        || ty.starts_with("fn(")
        || strip_keyword(ty, "unsafe").is_some()
        || strip_keyword(ty, "extern").is_some()
        || ty.starts_with('[')
}

/// Splits a list of types at the top level.
fn split_type_list(text: &str) -> Option<Vec<&str>> {
    split_top(text, ',')
}

/// Splits a type text at each `separator` at the top level. A function type has a
/// `->`, and that `>` has no match, so such a text gets `None`.
fn split_top(text: &str, separator: char) -> Option<Vec<&str>> {
    if text.contains("->") {
        return None;
    }
    let (mut parts, mut depth, mut start) = (Vec::new(), 0_i32, 0);
    for (at, c) in text.char_indices() {
        match c {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            _ if c == separator && depth == 0 => {
                parts.push(&text[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    if start < text.len() {
        parts.push(&text[start..]);
    }
    Some(parts)
}

/// True for the function `default` of an `impl Default for T` block. In its
/// body, `Default::default()` is a call of the function itself.
fn is_own_default(function: &ast::Fn) -> bool {
    if function.name().is_none_or(|name| name.text() != "default") {
        return false;
    }
    function
        .syntax()
        .parent()
        .and_then(|list| list.parent())
        .and_then(ast::Impl::cast)
        .and_then(|block| block.trait_())
        .is_some_and(|of| {
            let text = of.syntax().text().to_string();
            text.rsplit("::")
                .next()
                .is_some_and(|last| last.trim() == "Default")
        })
}

/// True for `_` and a lone binding, also `x @ _`. A binding with another
/// subpattern, `x @ (1 | 2)`, matches only what its subpattern matches, so it is
/// no catch-all.
fn is_catch_all(arm: &ast::MatchArm) -> bool {
    if arm.guard().is_some() {
        return false;
    }
    match arm.pat() {
        Some(ast::Pat::WildcardPat(_)) => true,
        Some(ast::Pat::IdentPat(ident)) => {
            ident
                .pat()
                .is_none_or(|sub| matches!(sub, ast::Pat::WildcardPat(_)))
                && ident
                    .name()
                    .is_some_and(|name| name.text().chars().next().is_some_and(char::is_lowercase))
        }
        _ => false,
    }
}

/// The schema sites of the rewrites with a schema form. The rewrites of one
/// switch share one site, in the order of the rewrites.
pub fn schema_sites(rewrites: &[Rewrite]) -> Vec<Site> {
    let mut sites: Vec<Site> = Vec::new();
    for rewrite in rewrites {
        let Some(form) = &rewrite.schema else {
            continue;
        };
        let mutant = Mutant {
            id: rewrite.id,
            replacement: "",
            operator: rewrite.operator,
            text: Some(rewrite.replacement.clone()),
            group: rewrite.group.as_ref().map(|(group, _)| *group),
            equivalent: rewrite.equivalent,
        };
        let same = sites.iter_mut().find(|site| {
            site.range == form.range
                && site.shape == form.shape
                && site.origin.as_ref() == Some(&rewrite.range)
        });
        match same {
            Some(site) => site.mutants.push(mutant),
            None => sites.push(Site {
                range: form.range.clone(),
                shape: form.shape,
                form: form.form.clone(),
                mutants: vec![mutant],
                item: rewrite.item.clone(),
                under_cfg: rewrite.under_cfg,
                origin: Some(rewrite.range.clone()),
            }),
        }
    }
    sites
}

/// Applies one mutant to the original text.
pub fn apply(original: &str, range: &Range<usize>, replacement: &str) -> String {
    let mut text = String::with_capacity(original.len() + replacement.len());
    text.push_str(&original[..range.start]);
    text.push_str(replacement);
    text.push_str(&original[range.end..]);
    text
}

/// Writes a probe build of a file. Each mutant id in `probes` gets an undefined
/// name at its place, so the compiler reports the mutants that a build reads.
pub fn render_probe<'a>(
    original: &str,
    probes: impl IntoIterator<Item = (u64, &'a ProbeSpot)>,
) -> String {
    // Each entry is an offset and a text to insert there. An outer wrap opens
    // before an inner one and closes after it.
    let mut opens: Vec<(usize, usize, String)> = Vec::new();
    let mut closes: Vec<(usize, usize, String, &str)> = Vec::new();
    for (id, probe) in probes {
        let name = format!("{PROBE_PREFIX}{id:x}");
        let (range, open, close) = match probe {
            ProbeSpot::Wrap(range) => (range, format!("({{ {name}; "), " })"),
            ProbeSpot::ArmBody(range) => (range, format!("{{ {name}; "), " }"),
            ProbeSpot::ShorthandField(range) => {
                let field_name = &original[range.clone()];
                (range, format!("{field_name}: ({{ {name}; "), " })")
            }
            ProbeSpot::AfterBrace(offset) => {
                opens.push((*offset, usize::MAX, format!(" {name}; ")));
                continue;
            }
        };
        closes.push((range.end, range.start, open.clone(), close));
        opens.push((range.start, usize::MAX - range.end, open));
    }
    opens.sort();
    // The text of the open orders the wraps of one range, so each close matches.
    closes.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| (b.1, &b.2).cmp(&(a.1, &a.2))));
    let mut out = String::with_capacity(original.len() + opens.len() * 32);
    let (mut open_at, mut close_at, mut cursor) = (0, 0, 0);
    while open_at < opens.len() || close_at < closes.len() {
        let next_open = opens.get(open_at).map_or(usize::MAX, |entry| entry.0);
        let next_close = closes.get(close_at).map_or(usize::MAX, |entry| entry.0);
        let offset = next_open.min(next_close);
        out.push_str(&original[cursor..offset]);
        cursor = offset;
        // A close at an offset comes first: the expression before it ends there.
        if next_close <= next_open {
            out.push_str(closes[close_at].3);
            close_at += 1;
        } else {
            out.push_str(&opens[open_at].2);
            open_at += 1;
        }
    }
    out.push_str(&original[cursor..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(ty: &str) -> Vec<String> {
        return_values(ty).unwrap_or_default()
    }

    #[test]
    fn a_wrapper_holds_the_values_of_its_type() {
        assert_eq!(
            values("Option<bool>"),
            ["None", "Some(true)", "Some(false)"]
        );
        assert_eq!(values("Result<u8,E>"), ["Ok(0)", "Ok(1)"]);
        assert_eq!(values("Vec<u8>"), ["Vec::new()", "vec![0]", "vec![1]"]);
        assert_eq!(values("Box<bool>"), ["Box::new(true)", "Box::new(false)"]);
        assert_eq!(values("Arc<bool>"), ["Arc::new(true)", "Arc::new(false)"]);
        assert_eq!(values("std::option::Option<u8>")[0], "None");
    }

    #[test]
    fn a_tuple_holds_each_mix_of_its_values() {
        assert_eq!(
            values("Result<(u64,&str),Error>"),
            [
                "Ok((0, \"\"))",
                "Ok((0, \"xyzzy\"))",
                "Ok((1, \"\"))",
                "Ok((1, \"xyzzy\"))"
            ]
        );
        assert_eq!(values("(bool,)"), ["(true,)", "(false,)"]);
    }

    #[test]
    fn a_type_with_no_entry_gets_the_default_when_a_default_can_exist() {
        assert_eq!(values("fmt::Result"), ["Ok(Default::default())"]);
        assert_eq!(values("Self"), ["Default::default()"]);
        assert_eq!(values("Identifier"), ["Default::default()"]);
        assert_eq!(values("HashMap<K,V>"), ["Default::default()"]);
        assert_eq!(values("Result<Foo,E>"), ["Ok(Default::default())"]);
        assert_eq!(values("Option<Foo>"), ["None", "Some(Default::default())"]);
        for ty in [
            "&mut str",
            "&dyn Foo",
            "*const u8",
            "impl Display",
            "dyn Foo",
            "!",
            "fn(u8)->u8",
            "unsafe fn()",
            "extern\"C\"fn(u8)",
            "[u8]",
        ] {
            assert_eq!(return_values(ty), None, "{ty}");
        }
        assert_eq!(values("Option<&dyn Foo>"), ["None"]);
    }

    #[test]
    fn borrowed_array_and_iterator_types_get_return_values() {
        let leaked = [
            "Vec::leak(Vec::new())",
            "Vec::leak(vec![0])",
            "Vec::leak(vec![1])",
        ];
        let boxed_default = ["Box::leak(Box::new(Default::default()))"];
        let iter_u8 = [
            "::std::iter::empty()",
            "::std::iter::once(0)",
            "::std::iter::once(1)",
        ];
        for (ty, values) in [
            ("&[u8]", &leaked[..]),
            ("&'a mut [u8]", &leaked),
            ("&mut[u8]", &leaked),
            (
                "&[Foo]",
                &[
                    "Vec::leak(Vec::new())",
                    "Vec::leak(vec![Default::default()])",
                ],
            ),
            (
                "Option<&'a [u8]>",
                &[
                    "None",
                    "Some(Vec::leak(Vec::new()))",
                    "Some(Vec::leak(vec![0]))",
                    "Some(Vec::leak(vec![1]))",
                ],
            ),
            (
                "&bool",
                &["Box::leak(Box::new(true))", "Box::leak(Box::new(false))"],
            ),
            ("&mut Foo", &boxed_default),
            ("&'a mutex::Guard", &boxed_default),
            (
                "anyhow::Result<&Value>",
                &["Ok(Box::leak(Box::new(Default::default())))"],
            ),
            ("[&'a str; 6]", &["[\"\"; 6]", "[\"xyzzy\"; 6]"]),
            ("[u8; N]", &["[0; N]", "[1; N]"]),
            ("Option<[u8; 4]>", &["None", "Some([0; 4])", "Some([1; 4])"]),
            ("Result<[u8; 4], E>", &["Ok([0; 4])", "Ok([1; 4])"]),
            (
                "impl Iterator<Item = &str> + '_",
                &[
                    "::std::iter::empty()",
                    "::std::iter::once(\"\")",
                    "::std::iter::once(\"xyzzy\")",
                ],
            ),
            ("impl std::iter::Iterator<Item = u8>", &iter_u8),
            ("impl ::std::iter::Iterator<Item = u8>", &iter_u8),
            ("impl 'a + Iterator<Item = u8>", &iter_u8),
            ("impl (Iterator<Item = u8>) + 'a", &iter_u8),
            (
                "Option<impl Iterator<Item = u8>>",
                &[
                    "None",
                    "Some(::std::iter::empty())",
                    "Some(::std::iter::once(0))",
                    "Some(::std::iter::once(1))",
                ],
            ),
            (
                "Result<impl Iterator<Item = u8>, E>",
                &[
                    "Ok(::std::iter::empty())",
                    "Ok(::std::iter::once(0))",
                    "Ok(::std::iter::once(1))",
                ],
            ),
            (
                "&'a (impl Iterator<Item = u8> + 'a)",
                &[
                    "Box::leak(Box::new(::std::iter::empty()))",
                    "Box::leak(Box::new(::std::iter::once(0)))",
                    "Box::leak(Box::new(::std::iter::once(1)))",
                ],
            ),
            ("(bool)", &["true", "false"]),
            ("impl Iterator<Item = dyn Foo>", &["::std::iter::empty()"]),
        ] {
            let source = format!("fn f() -> {ty} {{ todo!() }}");
            let expected: Vec<String> = values
                .iter()
                .map(|value| format!("fn f() -> {ty} {{ {value} }}"))
                .collect();
            assert_eq!(only_operator(&source, "return-value"), expected, "{ty}");
        }
    }

    #[test]
    fn an_opaque_return_value_is_only_a_rebuild() {
        let found = found(
            "fn f() -> impl Iterator<Item = u8> { x() }\n\
             fn g() -> &'static [u8] { x() }\n\
             fn h<'a>() -> Option<impl 'a + Iterator<Item = u8>> { x() }\n\
             fn k() -> Result<impl ::std::iter::Iterator<Item = u8>, E> { x() }\n\
             fn m() -> [u8; my_impl as usize] { x() }",
        );
        let forms: Vec<bool> = found.rewrites.iter().map(|r| r.schema.is_some()).collect();
        assert_eq!(
            forms,
            [
                false, false, false, // impl Iterator<Item = u8>
                true, true, true, // &'static [u8]
                false, false, false, false, // Option<impl 'a + Iterator<Item = u8>>
                false, false, false, // Result<impl ::std::iter::Iterator<Item = u8>, E>
                true, true, // [u8; my_impl as usize]
            ]
        );
    }

    #[test]
    fn a_match_guard_gets_each_constant() {
        let source = "fn f(a: u8) -> u8 { match a { x if x > 1 => 2, _ => 3 } }";
        let found = only_operator(source, "match-guard");
        assert_eq!(found.len(), 2);
        assert!(found[0].contains("x if true =>"), "{}", found[0]);
        assert!(found[1].contains("x if false =>"), "{}", found[1]);
    }

    #[test]
    fn a_match_guard_gets_each_constant_without_a_catch_all_arm_too() {
        let source = "fn f(a: Option<u8>) -> u8 { match a { Some(x) if x.is_power_of_two() => 1, Some(_) => 2, None => 3 } }";
        assert_eq!(
            only_operator(source, "match-guard"),
            [
                source.replace("x.is_power_of_two()", "true"),
                source.replace("x.is_power_of_two()", "false"),
            ]
        );
        assert!(only_operator(source, "deleted-match-arm").is_empty());
        let exhaustive =
            "fn f(a: bool) -> u8 { match a { true if g() => 1, true => 2, false => 3 } }";
        assert_eq!(only_operator(exhaustive, "match-guard").len(), 2);
    }

    fn found(source: &str) -> FileRewrites {
        let Ok(found) = find_rewrites(source, Edition::Edition2021, "src/lib.rs") else {
            panic!("the source parses");
        };
        found
    }

    /// The operator and the text after the splice, without the id.
    /// The mutants of a run, so without the equivalent ones.
    fn results(source: &str) -> Vec<(&'static str, String)> {
        found(source)
            .rewrites
            .iter()
            .filter(|r| r.equivalent.is_none())
            .map(|r| (r.operator, apply(source, &r.range, &r.replacement)))
            .collect()
    }

    fn only_operator(source: &str, operator: &str) -> Vec<String> {
        results(source)
            .into_iter()
            .filter(|(name, _)| *name == operator)
            .map(|(_, text)| text)
            .collect()
    }

    #[test]
    fn arithmetic_operators_swap() {
        for (op, swapped) in [
            ("+", &["-", "*"][..]),
            ("-", &["+", "/"]),
            ("*", &["/", "+"]),
            ("/", &["*", "%"]),
            ("%", &["/", "+"]),
            ("&", &["|", "^"]),
            ("|", &["&"]),
            ("^", &["&", "|"]),
            ("<<", &[">>"]),
            (">>", &["<<"]),
        ] {
            let source = |op: &str| format!("fn f(a: u8, b: u8) {{ let _ = a {op} b; }}");
            let expected: Vec<String> = swapped.iter().map(|op| source(op)).collect();
            assert_eq!(
                only_operator(&source(op), "arithmetic-operator"),
                expected,
                "{op}"
            );
        }
    }

    #[test]
    fn compound_assignment_swaps() {
        for (op, swapped) in [
            ("+=", &["-=", "*="][..]),
            ("-=", &["+=", "/="]),
            ("*=", &["/=", "+="]),
            ("/=", &["*=", "%="]),
            ("%=", &["/=", "+="]),
            ("&=", &["|="]),
            ("|=", &["&="]),
            ("^=", &["&=", "|="]),
            ("<<=", &[">>="]),
            (">>=", &["<<="]),
        ] {
            let source = |op: &str| format!("fn f(mut a: u8) {{ a {op} 2; }}");
            let expected: Vec<String> = swapped.iter().map(|op| source(op)).collect();
            assert_eq!(
                only_operator(&source(op), "arithmetic-operator"),
                expected,
                "{op}"
            );
        }
    }

    #[test]
    fn comparison_and_logic_stay_in_the_schema_tier() {
        let source = "fn f(a: u8, b: bool) { let _ = a == 1 && b || a < 2; }";
        assert!(only_operator(source, "arithmetic-operator").is_empty());
    }

    #[test]
    fn unary_operators_are_removed() {
        assert_eq!(
            only_operator("fn f(a: bool) { let _ = !a; }", "unary-operator"),
            ["fn f(a: bool) { let _ = a; }"]
        );
        assert_eq!(
            only_operator("fn f(a: i8) { let _ = -a; }", "unary-operator"),
            ["fn f(a: i8) { let _ = a; }"]
        );
        assert!(only_operator("fn f(a: &u8) { let _ = *a; }", "unary-operator").is_empty());
    }

    /// The schema tier has `!(!a)` for this condition, and that is the same mutant.
    #[test]
    fn a_negated_condition_is_not_a_second_mutant() {
        assert!(only_operator("fn f(a: bool) { if !a {} }", "unary-operator").is_empty());
        assert!(only_operator("fn f(a: bool) { while !a {} }", "unary-operator").is_empty());
        assert_eq!(
            only_operator("fn f(a: bool) { if b(!a) {} }", "unary-operator"),
            ["fn f(a: bool) { if b(a) {} }"]
        );
    }

    #[test]
    fn return_values_follow_the_type() {
        for (ty, values) in [
            ("bool", &["true", "false"][..]),
            ("u32", &["0", "1"]),
            ("i64", &["0", "1", "-1"]),
            ("f64", &["0.0", "1.0", "-1.0"]),
            ("String", &["String::new()", "\"xyzzy\".into()"]),
            ("&'static str", &["\"\"", "\"xyzzy\""]),
            ("Option<u8>", &["None", "Some(0)", "Some(1)"]),
            ("std::option::Option<u8>", &["None", "Some(0)", "Some(1)"]),
            ("Result<u8, E>", &["Ok(0)", "Ok(1)"]),
            ("io::Result<()>", &["Ok(())"]),
            ("Vec<u8>", &["Vec::new()", "vec![0]", "vec![1]"]),
        ] {
            let source = format!("fn f() -> {ty} {{ todo!() }}");
            let expected: Vec<String> = values
                .iter()
                .map(|value| format!("fn f() -> {ty} {{ {value} }}"))
                .collect();
            assert_eq!(only_operator(&source, "return-value"), expected, "{ty}");
        }
    }

    #[test]
    fn unit_function_gets_an_empty_body() {
        assert_eq!(
            only_operator("fn f() { g(); }", "return-value"),
            ["fn f() { () }"]
        );
        assert!(only_operator("fn f() {}", "return-value").is_empty());
        assert!(only_operator("fn f() { () }", "return-value").is_empty());
    }

    #[test]
    fn a_body_with_the_same_value_gives_no_mutant() {
        assert_eq!(
            only_operator("fn f() -> bool { true }", "return-value"),
            ["fn f() -> bool { false }"]
        );
    }

    #[test]
    fn unknown_return_types_are_counted() {
        for source in [
            "fn f() -> impl Display { x() }",
            "fn f() -> *const u8 { x() }",
            "fn f() -> &'static mut str { x() }",
        ] {
            let found = found(source);
            assert_eq!(found.unknown_return_types, 1, "{source}");
            assert!(found.rewrites.is_empty(), "{source}");
        }
    }

    #[test]
    fn the_default_function_of_a_default_impl_gets_no_call_of_itself() {
        for source in [
            "struct S(u8);\nimpl Default for S { fn default() -> Self { S(7) } }",
            "struct S(u8);\nimpl core::default::Default for S { fn default() -> S { S(7) } }",
        ] {
            let found = found(source);
            assert!(found.rewrites.is_empty(), "{source}");
            assert_eq!(found.unknown_return_types, 1, "{source}");
        }
        // Controls: `default` outside a `Default` block, and another function
        // of a type with a `Default` block.
        let inherent = "struct S(u8);\nimpl S { fn default() -> Self { S(7) } }";
        assert_eq!(only_operator(inherent, "return-value").len(), 1);
        let other = "struct S(u8);\nimpl Default for S { fn default() -> Self { S(7) } }\nimpl S { fn new() -> Self { S(1) } }";
        assert_eq!(only_operator(other, "return-value").len(), 1);
    }

    #[test]
    fn a_shift_to_the_left_after_a_cast_gets_parentheses() {
        // `x as u32 << 3` does not parse: `<<` after a type starts generic arguments.
        let source = "fn f(x: u64) { let _ = x as u32 >> 3; }";
        assert_eq!(
            only_operator(source, "arithmetic-operator"),
            ["fn f(x: u64) { let _ = (x as u32) << 3; }"]
        );
        // The arm of the schema switch has the same text.
        let sites = schema_sites(&found(source).rewrites);
        let Some(site) = sites
            .iter()
            .find(|site| site.mutants[0].operator == "arithmetic-operator")
        else {
            panic!("the shift has a schema site: {sites:?}");
        };
        assert_eq!(
            crate::mutation::schema::mutated_text(source, site, &site.mutants[0]),
            "(x as u32) << 3"
        );
        // The cast is the last part of the left operand.
        let nested = "fn f(a: u32, b: u64) { let _ = a * b as u32 >> 3; }";
        assert!(
            only_operator(nested, "arithmetic-operator")
                .contains(&"fn f(a: u32, b: u64) { let _ = (a * b as u32) << 3; }".to_owned())
        );
        // Controls: no cast, and a cast that has parentheses.
        assert_eq!(
            only_operator("fn f(x: u32) { let _ = x >> 3; }", "arithmetic-operator"),
            ["fn f(x: u32) { let _ = x << 3; }"]
        );
        assert_eq!(
            only_operator(
                "fn f(x: u64) { let _ = (x as u32) >> 3; }",
                "arithmetic-operator"
            ),
            ["fn f(x: u64) { let _ = (x as u32) << 3; }"]
        );
    }

    #[test]
    fn unsafe_and_bodiless_functions_get_no_return_mutant() {
        assert!(only_operator("unsafe fn f() -> u8 { 1 }", "return-value").is_empty());
        assert!(only_operator("trait T { fn f() -> u8; }", "return-value").is_empty());
    }

    #[test]
    fn match_arms_are_deleted_only_with_a_catch_all() {
        let source = "fn f(x: u8) -> u8 { match x { 1 => 2, 3 => 4, _ => 5 } }";
        assert_eq!(
            only_operator(source, "deleted-match-arm"),
            [
                "fn f(x: u8) -> u8 { match x {  3 => 4, _ => 5 } }",
                "fn f(x: u8) -> u8 { match x { 1 => 2,  _ => 5 } }",
            ]
        );
        let binding = "fn f(x: u8) -> u8 { match x { 1 => 2, y => y } }";
        assert_eq!(only_operator(binding, "deleted-match-arm").len(), 1);
        let none = "fn f(x: bool) -> u8 { match x { true => 2, false => 3 } }";
        assert!(only_operator(none, "deleted-match-arm").is_empty());
        let guarded = "fn f(x: u8) -> u8 { match x { y if y > 1 => 2, _ => 3 } }";
        assert_eq!(only_operator(guarded, "deleted-match-arm").len(), 1);
        let upper = "fn f(x: Option<u8>) -> u8 { match x { Some(_) => 2, None => 3 } }";
        assert!(only_operator(upper, "deleted-match-arm").is_empty());
        let bound = "fn f(x: u8) -> u8 { match x { 0 => 1, y @ (2 | 3) => y, _ => 4 } }";
        assert_eq!(
            only_operator(bound, "deleted-match-arm"),
            [
                "fn f(x: u8) -> u8 { match x {  y @ (2 | 3) => y, _ => 4 } }",
                "fn f(x: u8) -> u8 { match x { 0 => 1,  _ => 4 } }",
            ]
        );
        let only_bound = "fn f(x: u8) -> u8 { match x { 0 => 1, y @ 1..=255 => y } }";
        assert!(only_operator(only_bound, "deleted-match-arm").is_empty());
        let bound_wildcard = "fn f(x: u8) -> u8 { match x { 0 => 1, y @ _ => y } }";
        assert_eq!(
            only_operator(bound_wildcard, "deleted-match-arm"),
            ["fn f(x: u8) -> u8 { match x {  y @ _ => y } }"]
        );
    }

    #[test]
    fn a_struct_field_is_deleted_only_with_a_base() {
        let source = "fn f(b: S) -> S { S { a: 1, c, ..b } }";
        assert_eq!(
            only_operator(source, "deleted-struct-field"),
            [
                "fn f(b: S) -> S { S {  c, ..b } }",
                "fn f(b: S) -> S { S { a: 1,  ..b } }",
            ]
        );
        let last = "const X: S = S {\n    a: 1,\n    c: g(),\n    ..S::DEFAULT\n};";
        assert_eq!(
            only_operator(last, "deleted-struct-field")[1],
            "const X: S = S {\n    a: 1,\n    \n    ..S::DEFAULT\n};"
        );
        assert!(
            only_operator("fn f() -> S { S { a: 1, c: 2 } }", "deleted-struct-field").is_empty()
        );
        assert!(
            only_operator(
                "fn f(s: S) { let S { a, .. } = s; }",
                "deleted-struct-field"
            )
            .is_empty()
        );
        let rewrites = found(source);
        let mut fields = rewrites
            .rewrites
            .iter()
            .filter(|r| r.operator == "deleted-struct-field");
        assert!(fields.all(|r| r.schema.is_none()));
        assert_eq!(
            all_probes(source),
            "fn f(b: S) -> S { P;  S { a: ({ P; 1 }), c: ({ P; c }), ..b } }"
        );
        let with_cfg = "fn f(b: S, d: u8) -> S { S { #[cfg(test)] a: 1, #[cfg(feature = \"extra\")] c: 2, #[cfg(feature = \"extra\")] d, e: 3, ..b } }";
        let cfg_found = found(with_cfg);
        let cfg_fields: Vec<(bool, String)> = cfg_found
            .rewrites
            .iter()
            .filter(|r| r.operator == "deleted-struct-field")
            .map(|r| (r.under_cfg, with_cfg[r.range.clone()].to_owned()))
            .collect();
        assert_eq!(
            cfg_fields,
            [
                (true, "#[cfg(feature = \"extra\")] c: 2,".to_owned()),
                (true, "#[cfg(feature = \"extra\")] d,".to_owned()),
                (false, "e: 3,".to_owned()),
            ]
        );
        assert_eq!(
            all_probes(with_cfg),
            "fn f(b: S, d: u8) -> S { P;  S { #[cfg(test)] a: 1, #[cfg(feature = \"extra\")] c: ({ P; 2 }), #[cfg(feature = \"extra\")] d: ({ P; d }), e: ({ P; 3 }), ..b } }"
        );
    }

    #[test]
    fn test_code_attributes_patterns_and_types_have_no_mutant() {
        for source in [
            "#[cfg(test)] mod t { fn f() -> u8 { 1 + 2 } }",
            "#[test] fn f() { let _ = 1 + 2; }",
            "#[doc = 1 + 2] struct S;",
            "struct S; fn f(_: [u8; 1 + 2]) {}",
        ] {
            assert!(
                only_operator(source, "arithmetic-operator").is_empty(),
                "{source}"
            );
        }
    }

    #[test]
    fn a_constant_context_is_marked() {
        let source = "const fn f(a: u8) -> u8 { a << 1 }\nfn g(a: u8) -> u8 { a << 1 }\nconst X: u8 = 1 << 2;\n";
        let flags: Vec<(usize, bool)> = found(source)
            .rewrites
            .iter()
            .filter(|rewrite| rewrite.operator == "arithmetic-operator")
            .map(|rewrite| (rewrite.range.start, rewrite.constant))
            .collect();
        assert_eq!(flags.len(), 3, "{flags:?}");
        let line_two = source.find('\n').unwrap_or(0);
        let line_three = source.rfind("const").unwrap_or(0);
        for (start, constant) in flags {
            let in_g = start > line_two && start < line_three;
            assert_eq!(constant, !in_g, "{start}");
        }
    }

    #[test]
    fn a_closure_body_in_a_constant_gets_a_schema_form() {
        let source = "const F: fn(u8) -> u8 = |a| a << 1;";
        let found = found(source);
        assert_eq!(found.rewrites.len(), 1);
        assert!(!found.rewrites[0].constant);
        assert!(found.rewrites[0].schema.is_some());
    }

    #[test]
    fn a_rebuild_can_mutate_a_constant_context() {
        assert_eq!(
            only_operator("const X: u8 = 1 << 2;", "arithmetic-operator"),
            ["const X: u8 = 1 >> 2;"]
        );
        assert_eq!(
            only_operator("const fn f() -> u8 { 1 }", "return-value"),
            ["const fn f() -> u8 { 0 }"]
        );
    }

    #[test]
    fn a_cfg_marks_the_mutant() {
        let under_cfg = found("#[cfg(any())] fn f() { let _ = 1 + 2; }").rewrites;
        assert!(!under_cfg.is_empty());
        assert!(under_cfg.iter().all(|r| r.under_cfg));
        let plain = found("fn f() { let _ = 1 + 2; }").rewrites;
        assert!(!plain.is_empty());
        assert!(plain.iter().all(|r| !r.under_cfg));
    }

    #[test]
    fn equal_sites_have_different_ids_and_an_edit_elsewhere_keeps_them() {
        let source = "fn f(a: u8) { let _ = a << 1; let _ = a << 1; }";
        let ids: Vec<u64> = found(source)
            .rewrites
            .iter()
            .filter(|r| r.operator == "arithmetic-operator")
            .map(|r| r.id)
            .collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        let moved = found("\n\n// A comment.\nfn f(a: u8) { let _ = a << 1; let _ = a << 1; }");
        let moved_ids: Vec<u64> = moved
            .rewrites
            .iter()
            .filter(|r| r.operator == "arithmetic-operator")
            .map(|r| r.id)
            .collect();
        assert_eq!(ids, moved_ids);
    }

    #[test]
    fn crlf_offsets_map_to_the_original_text() {
        let source = "fn f(a: u8) {\r\n  let _ = a\r\n    << 1;\r\n}\r\n";
        let results = only_operator(source, "arithmetic-operator");
        assert_eq!(
            results,
            ["fn f(a: u8) {\r\n  let _ = a\r\n    >> 1;\r\n}\r\n"]
        );
    }

    fn all_probes(source: &str) -> String {
        let found = found(source);
        let probes = found.rewrites.iter().map(|r| (r.id, &r.probe));
        let mut text = render_probe(source, probes);
        for rewrite in &found.rewrites {
            text = text.replace(&format!("{PROBE_PREFIX}{:x}", rewrite.id), "P");
        }
        text
    }

    #[test]
    fn probe_wraps_an_expression_and_opens_a_body() {
        assert_eq!(
            all_probes("fn f() -> u8 { 1 << 2 }"),
            "fn f() -> u8 { P;  P;  ({ P; 1 << 2 }) }"
        );
    }

    #[test]
    fn probe_nests_outer_around_inner() {
        let text = all_probes("const X: u8 = 1 << !2;");
        assert_eq!(text, "const X: u8 = ({ P; 1 << ({ P; !2 }) });");
    }

    #[test]
    fn probe_of_touching_expressions_closes_before_it_opens() {
        let text = all_probes("const X: bool = !!a;");
        assert_eq!(text, "const X: bool = ({ P; !({ P; !a }) });");
    }

    #[test]
    fn probe_of_an_arm_wraps_only_its_expression() {
        let text = all_probes("const X: u8 = match 1 { 1 => 2, _ => 3 };");
        assert_eq!(text, "const X: u8 = match 1 { 1 => { P; 2 }, _ => 3 };");
    }

    /// The disabled code of a probe build must also parse.
    #[test]
    fn probe_of_a_block_arm_with_no_comma_stays_a_block() {
        let text = all_probes("const X: u8 = match 1 { 1 => { 2 } 2 => 3 << 4, _ => 5 };");
        assert_eq!(
            text,
            "const X: u8 = match 1 { 1 => { P; { 2 } } 2 => ({ P; { P; 3 << 4 } }), _ => 5 };"
        );
    }
}
