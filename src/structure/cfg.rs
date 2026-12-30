//! The logic of `cfg` conditions: which condition no build can meet, which
//! condition every build meets, and which code a production build has.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use cargo_metadata::Package;
use ra_ap_syntax::ast::{self, HasAttrs};
use ra_ap_syntax::{AstNode, AstToken, NodeOrToken, SyntaxKind, SyntaxNode};

use crate::attrs::{is_test_attribute, module_paths, split_list};

/// A `cfg` condition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// A setting, for example `unix` or `feature="std"`.
    Atom(String),
    /// Each part holds.
    All(Vec<Self>),
    /// At least one part holds.
    Any(Vec<Self>),
    /// The part does not hold.
    Not(Box<Self>),
    /// `true` or `false`.
    Constant(bool),
}

/// The start of an atom for a Cargo feature.
const FEATURE: &str = "feature=\"";
/// The most settings that the search tries. Each one doubles the work.
const MAX_ATOMS: usize = 12;

/// The name of the feature in an atom.
fn feature_of(atom: &str) -> Option<&str> {
    atom.strip_prefix(FEATURE)?.strip_suffix('"')
}

impl Condition {
    /// The condition that this one or `other` holds.
    pub fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Any(parts), one) | (one, Self::Any(parts)) if parts.is_empty() => one,
            (Self::Constant(false), one) | (one, Self::Constant(false)) => one,
            (one, other) if one == other => one,
            (Self::All(parts), _) | (_, Self::All(parts)) if parts.is_empty() => Self::All(parts),
            (one, other) => Self::Any(vec![one, other]),
        }
    }

    /// The condition that this one and `other` hold.
    pub fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::All(parts), one) | (one, Self::All(parts)) if parts.is_empty() => one,
            (one, other) => Self::All(vec![one, other]),
        }
    }

    /// Reads a condition with no whitespace, for example `all(unix,feature="a")`.
    pub fn parse(text: &str) -> Self {
        let text = text.trim_end_matches(',');
        let list = |name: &str| {
            let inner = text.strip_prefix(name)?.strip_suffix(')')?;
            Some(split_list(inner).into_iter().map(Self::parse).collect())
        };
        if let Some(parts) = list("all(") {
            return Self::All(parts);
        }
        if let Some(parts) = list("any(") {
            return Self::Any(parts);
        }
        if let Some(inner) = text
            .strip_prefix("not(")
            .and_then(|rest| rest.strip_suffix(')'))
        {
            return Self::Not(Box::new(Self::parse(inner)));
        }
        match text {
            "true" => Self::Constant(true),
            "false" => Self::Constant(false),
            _ => Self::Atom(text.to_owned()),
        }
    }

    /// The names of the features, in the order of the text.
    pub fn features(&self) -> Vec<&str> {
        match self {
            Self::Atom(atom) => feature_of(atom).into_iter().collect(),
            Self::All(parts) | Self::Any(parts) => parts.iter().flat_map(Self::features).collect(),
            Self::Not(part) => part.features(),
            Self::Constant(_) => Vec::new(),
        }
    }

    fn atoms(&self, into: &mut BTreeSet<String>) {
        match self {
            Self::Atom(atom) => {
                into.insert(atom.clone());
            }
            Self::All(parts) | Self::Any(parts) => {
                for part in parts {
                    part.atoms(into);
                }
            }
            Self::Not(part) => part.atoms(into),
            Self::Constant(_) => {}
        }
    }

    fn holds(&self, on: &dyn Fn(&str) -> bool) -> bool {
        match self {
            Self::Atom(atom) => on(atom),
            Self::All(parts) => parts.iter().all(|part| part.holds(on)),
            Self::Any(parts) => parts.iter().any(|part| part.holds(on)),
            Self::Not(part) => !part.holds(on),
            Self::Constant(value) => *value,
        }
    }
}

impl fmt::Display for Condition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |f: &mut fmt::Formatter<'_>, name: &str, parts: &[Self]| {
            write!(f, "{name}(")?;
            for part in parts {
                write!(f, "{part},")?;
            }
            write!(f, ")")
        };
        match self {
            Self::Atom(atom) => write!(f, "{atom}"),
            Self::All(parts) => list(f, "all", parts),
            Self::Any(parts) => list(f, "any", parts),
            Self::Not(part) => write!(f, "not({part})"),
            Self::Constant(value) => write!(f, "{value}"),
        }
    }
}

/// The `[features]` table: the values of each feature.
pub type Features = BTreeMap<String, Vec<String>>;

/// What the conditions around a guard say about the guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// A build can meet the guard, and a build can miss it.
    Open,
    /// No build meets the guard.
    Dead,
    /// Each build that reaches the guard meets it.
    Always,
    /// No build reaches the guard.
    Unreached,
    /// The conditions have too many settings to decide.
    Unknown,
}

/// Judges `own` inside the conditions `around`. `features` has the features
/// that turn on each other, or it is `None` when a build can set each feature
/// alone.
pub fn judge(around: &[Condition], own: &Condition, features: Option<&Features>) -> Verdict {
    let mut atoms = BTreeSet::new();
    own.atoms(&mut atoms);
    for condition in around {
        condition.atoms(&mut atoms);
    }
    let atoms: Vec<String> = atoms.into_iter().collect();
    if atoms.len() > MAX_ATOMS {
        return Verdict::Unknown;
    }
    let rules = rules(&atoms, features);
    let (mut met, mut missed) = (false, false);
    for bits in 0_u32..1 << atoms.len() {
        let on = |name: &str| {
            atoms
                .iter()
                .position(|atom| atom == name)
                .is_some_and(|index| bits & (1 << index) != 0)
        };
        let possible = rules
            .iter()
            .enumerate()
            .filter(|(index, _)| bits & (1 << index) != 0)
            .all(|(_, rule)| bits & rule.needs == rule.needs && bits & rule.excludes == 0);
        if !possible || !around.iter().all(|part| part.holds(&on)) {
            continue;
        }
        if own.holds(&on) {
            met = true;
        } else {
            missed = true;
        }
    }
    match (met, missed) {
        (true, true) => Verdict::Open,
        (false, true) => Verdict::Dead,
        (true, false) => Verdict::Always,
        (false, false) => Verdict::Unreached,
    }
}

/// The other atoms that a build with one atom has, and has not. Each bit is
/// the index of an atom.
#[derive(Default)]
struct AtomRule {
    needs: u32,
    excludes: u32,
}

fn rules(atoms: &[String], features: Option<&Features>) -> Vec<AtomRule> {
    let mask = |keep: &dyn Fn(&str) -> bool| {
        (0..)
            .zip(atoms)
            .filter(|(_, atom)| keep(atom))
            .fold(0_u32, |bits, (index, _)| bits | (1 << index))
    };
    let related = atoms.iter().filter_map(|atom| feature_of(atom)).count() > 1;
    atoms
        .iter()
        .map(|atom| {
            let mut rule = AtomRule::default();
            if let Some(name) = feature_of(atom) {
                if let Some(features) = features.filter(|_| related) {
                    let on = closure(features, [name]);
                    rule.needs = mask(&|other| feature_of(other).is_some_and(|f| on.contains(f)));
                }
            } else {
                rule.excludes = mask(&|other| excludes(atom, other));
            }
            rule
        })
        .collect()
}

/// True for two settings of one target property that no target has together.
fn excludes(atom: &str, other: &str) -> bool {
    const SINGLE: [&str; 6] = [
        "panic",
        "target_arch",
        "target_endian",
        "target_env",
        "target_os",
        "target_pointer_width",
    ];
    if matches!((atom, other), ("unix", "windows") | ("windows", "unix")) {
        return true;
    }
    let key = |atom: &str| Some(atom.split_once('=')?.0.to_owned());
    atom != other
        && key(atom).is_some_and(|k| SINGLE.contains(&k.as_str()) && key(other) == Some(k))
}

/// The `[features]` table of a package, with each feature that Cargo turns on.
/// `name/feature` also turns on the feature `name` when the dependency is
/// optional, and `name?/feature` does not.
pub fn feature_table(package: &Package) -> Features {
    let is_optional = |name: &str| {
        package
            .dependencies
            .iter()
            .any(|entry| entry.optional && entry.rename.as_ref().unwrap_or(&entry.name) == name)
    };
    let with_implied = |values: &Vec<String>| {
        let implied = values
            .iter()
            .filter_map(|value| Some(value.split_once('/')?.0))
            .filter(|name| is_optional(name))
            .map(str::to_owned);
        values.iter().cloned().chain(implied).collect()
    };
    let table = package.features.iter();
    table
        .map(|(name, values)| (name.clone(), with_implied(values)))
        .collect()
}

/// The features that `start` turns on, with `start` itself.
pub fn closure<'a>(
    features: &'a BTreeMap<String, Vec<String>>,
    start: impl IntoIterator<Item = &'a str>,
) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut queue: Vec<&str> = start.into_iter().collect();
    while let Some(name) = queue.pop() {
        if let Some(values) = features.get(name)
            && found.insert(name.to_owned())
        {
            queue.extend(values.iter().map(String::as_str));
        }
    }
    found
}

/// The conditions of one attribute.
pub enum Attribute {
    /// `#[cfg(..)]`.
    Cfg(Condition),
    /// `#[cfg_attr(.., ..)]`.
    CfgAttr {
        /// The condition of the attribute itself.
        when: Condition,
        /// The conditions of the `cfg_attr` attributes inside it.
        nested: Vec<Condition>,
        /// What each `cfg` and each test attribute inside it asks of the item:
        /// the item stays when the attribute does not apply.
        applied: Vec<Condition>,
    },
}

impl Attribute {
    /// Reads an attribute, or `None` for an attribute without a condition.
    pub fn of(attr: &ast::Attr) -> Option<Self> {
        Self::parse(&body(attr))
    }

    fn parse(body: &str) -> Option<Self> {
        let list = |name: &str| body.strip_prefix(name)?.strip_suffix(')');
        if let Some(inner) = list("cfg(") {
            return Some(Self::Cfg(Condition::parse(inner)));
        }
        let parts = split_list(list("cfg_attr(")?);
        let (own, inner) = parts.split_first()?;
        let when = Condition::parse(own);
        let (mut nested, mut applied) = (Vec::new(), Vec::new());
        for part in inner {
            if is_test_attribute(part) {
                applied.push(Condition::Atom("test".to_owned()));
            }
            let Some(attribute) = Self::parse(part) else {
                continue;
            };
            match attribute {
                Self::Cfg(condition) => applied.push(condition),
                Self::CfgAttr {
                    when,
                    nested: more,
                    applied: conditions,
                } => {
                    nested.push(when);
                    nested.extend(more);
                    applied.extend(conditions);
                }
            }
        }
        let applied = applied
            .into_iter()
            .map(|condition| {
                Condition::Any(vec![Condition::Not(Box::new(when.clone())), condition])
            })
            .collect();
        Some(Self::CfgAttr {
            when,
            nested,
            applied,
        })
    }

    /// What the attribute asks of its item.
    pub fn condition(self) -> Option<Condition> {
        match self {
            Self::Cfg(condition) => Some(condition),
            Self::CfgAttr { applied, .. } => {
                (!applied.is_empty()).then_some(Condition::All(applied))
            }
        }
    }
}

/// The condition of each file that a module can have, in the order of
/// [`crate::attrs::module_files`].
pub fn file_conditions(module: &ast::Module) -> Vec<Condition> {
    let (_, conditional) = module_paths(module, compact);
    let chosen: Vec<Condition> = conditional
        .iter()
        .map(|(_, condition)| Condition::parse(condition))
        .collect();
    let others = chosen.iter().cloned();
    let usual = others.map(|when| Condition::Not(Box::new(when))).collect();
    std::iter::once(Condition::All(usual))
        .chain(chosen)
        .collect()
}

/// The text between the brackets of an attribute, in the form of [`compact`].
fn body(attr: &ast::Attr) -> String {
    let text = compact(attr.syntax());
    text.trim_start_matches(['#', '!'])
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or_default()
        .to_owned()
}

/// The text of a node with no whitespace and no comments. A string has its
/// plain form, so `"f\x61st"` and `r"fast"` both give `"fast"`.
pub fn compact(node: &SyntaxNode) -> String {
    node.descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .filter(|token| !token.kind().is_trivia())
        .map(|token| {
            ast::String::cast(token.clone())
                .and_then(|text| text.value().ok().map(|value| value.into_owned()))
                .filter(|value| is_feature_name(value))
                .map_or_else(
                    || token.text().trim_start_matches("r#").to_owned(),
                    |value| format!("\"{value}\""),
                )
        })
        .collect()
}

/// True when each character can be in the name of a feature.
pub fn is_feature_name(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '+' | '.'))
}

/// The `cfg` conditions on `node` and on the nodes around it, the outer ones
/// first. The conditions stop before the attribute `until`.
pub fn conditions_around(node: &SyntaxNode, until: Option<&ast::Attr>) -> Vec<Condition> {
    let mut nodes: Vec<SyntaxNode> = node.ancestors().collect();
    nodes.reverse();
    let mut around = Vec::new();
    for owner in nodes.into_iter().filter_map(ast::AnyHasAttrs::cast) {
        for attr in owner.attrs() {
            if until == Some(&attr) {
                return around;
            }
            around.extend(Attribute::of(&attr).and_then(Attribute::condition));
        }
    }
    around
}

/// The builds that have a piece of code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Builds {
    /// No build.
    None,
    /// Only a build of the tests.
    Tests,
    /// Also a build for the users.
    Production,
}

/// The builds that have `node`, as its own attributes and the attributes
/// around it say.
pub fn builds_of(node: &SyntaxNode) -> Builds {
    let conditions = conditions_around(node, None);
    let never =
        |conditions: Vec<Condition>| judge(&[], &Condition::All(conditions), None) == Verdict::Dead;
    if never(conditions.clone()) {
        return Builds::None;
    }
    if node.ancestors().any(|node| has_test_attribute(&node))
        || never(conditions.into_iter().chain(no_tests()).collect())
    {
        Builds::Tests
    } else {
        Builds::Production
    }
}

/// The conditions of a build for the users.
fn no_tests() -> [Condition; 2] {
    ["test", "doctest"].map(|name| Condition::Not(Box::new(Condition::Atom(name.to_owned()))))
}

/// True when a production build can meet all the conditions. `features` is the
/// `[features]` table, when each build follows it.
pub fn is_in_production(conditions: &[Condition], features: Option<&Features>) -> bool {
    let all = conditions.iter().cloned().chain(no_tests()).collect();
    judge(&[], &Condition::All(all), features) != Verdict::Dead
}

fn has_test_attribute(node: &SyntaxNode) -> bool {
    ast::AnyHasAttrs::cast(node.clone())
        .is_some_and(|owner| owner.attrs().any(|attr| is_test_attribute(&body(&attr))))
}

/// True when an attribute on `node` removes it from each production build.
/// A walk from the root asks this for each node, so only a node with such an
/// attribute costs more than one look.
pub fn is_removed(node: &SyntaxNode) -> bool {
    let has_attribute = node
        .children()
        .any(|child| child.kind() == SyntaxKind::ATTR);
    has_attribute && builds_of(node) != Builds::Production
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guard_is_judged_with_its_surroundings_and_the_feature_list() {
        let features = BTreeMap::from([
            ("full".to_owned(), vec!["std".to_owned()]),
            ("std".to_owned(), Vec::new()),
        ]);
        let judged = |around: &[&str], own: &str| {
            let around: Vec<Condition> = around.iter().map(|text| Condition::parse(text)).collect();
            judge(&around, &Condition::parse(own), Some(&features))
        };
        assert_eq!(judged(&[], r#"feature="std""#), Verdict::Open);
        assert_eq!(judged(&[], r#"not(feature="std")"#), Verdict::Open);
        assert_eq!(
            judged(&[r#"feature="full""#], r#"feature="std""#),
            Verdict::Always
        );
        assert_eq!(
            judged(&[r#"feature="std""#], r#"feature="full""#),
            Verdict::Open
        );
        assert_eq!(
            judged(&[r#"feature="full""#], r#"all(unix,not(feature="std"),)"#),
            Verdict::Dead
        );
        assert_eq!(
            judged(&["unix", "not(unix)"], r#"feature="std""#),
            Verdict::Unreached
        );
        assert_eq!(
            judged(
                &[],
                r#"all(target_os="linux",target_os="macos",feature="std")"#
            ),
            Verdict::Dead
        );
    }

    #[test]
    fn an_attribute_tells_which_builds_have_the_item() {
        for (attribute, expected) in [
            ("cfg(test,)", Builds::Tests),
            ("cfg(test /* reason */)", Builds::Tests),
            ("cfg(all(unix, any(test, doctest)))", Builds::Tests),
            ("test /* reason */", Builds::Tests),
            ("cfg(any(),)", Builds::None),
            ("cfg_attr(all(), cfg(any()))", Builds::None),
            ("cfg(all(unix, not(unix)))", Builds::None),
            ("cfg(all(unix, windows))", Builds::None),
            ("cfg_attr(test, cfg(any()))", Builds::Production),
            ("cfg_attr(unix, cfg(feature = \"x\"))", Builds::Production),
            ("cfg_attr(all(), test)", Builds::Tests),
            ("cfg_attr(test, test)", Builds::Production),
            ("cfg(not(test))", Builds::Production),
            ("cfg(any(test, feature = \"x\"))", Builds::Production),
            ("inline", Builds::Production),
        ] {
            let text = format!("#[{attribute}]\nfn f() {{}}");
            let file = ast::SourceFile::parse(&text, ra_ap_syntax::Edition::Edition2024).tree();
            let found = file
                .syntax()
                .descendants()
                .find_map(ast::Fn::cast)
                .map(|function| builds_of(function.syntax()));
            assert_eq!(found, Some(expected), "{attribute}");
        }
    }
}
