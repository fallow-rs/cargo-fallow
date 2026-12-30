//! Helpers that read attributes and names from the syntax tree.
//!
//! The mutation walk and the module graph use these helpers. They read the
//! syntax only. A `cfg` condition has a value only when the condition alone
//! decides it, see [`cfg_constant`] and [`cfg_value_all_features`].

use ra_ap_syntax::ast::{self, HasAttrs, HasName};
use ra_ap_syntax::{
    AstNode, AstToken, Direction, NodeOrToken, SyntaxKind, SyntaxNode, SyntaxToken, TextSize,
};

/// The strongest class of the attributes on one node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrClass {
    Test,
    Cfg,
    Other,
}

pub fn attributes_of(node: &SyntaxNode) -> AttrClass {
    let Some(owner) = ast::AnyHasAttrs::cast(node.clone()) else {
        return AttrClass::Other;
    };
    let mut class = AttrClass::Other;
    for attr in owner.attrs() {
        match classify(&attr_body(&attr)) {
            AttrClass::Test => return AttrClass::Test,
            AttrClass::Cfg => class = AttrClass::Cfg,
            AttrClass::Other => {}
        }
    }
    class
}

/// The start of the first attribute or keyword of a node. The parser puts the
/// comments above an item in the node of the item, also a comment at the end of
/// the line before it.
pub fn start_after_comments(node: &SyntaxNode) -> TextSize {
    node.children_with_tokens()
        .find(|child| {
            !matches!(
                child.kind(),
                SyntaxKind::WHITESPACE | SyntaxKind::COMMENT | SyntaxKind::DOC_COMMENT
            )
        })
        .map_or_else(
            || node.text_range().start(),
            |child| child.text_range().start(),
        )
}

/// The text between the brackets of an attribute, without whitespace.
pub fn attr_body(attr: &ast::Attr) -> String {
    let text: String = attr
        .syntax()
        .text()
        .to_string()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let body = text
        .strip_prefix("#!")
        .or_else(|| text.strip_prefix('#'))
        .unwrap_or(&text);
    body.trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned()
}

/// The body of each attribute that `attr` can apply, in the form of
/// [`attr_body`]: the attributes inside `cfg_attr(..)`, because one `cfg`
/// branch can apply them, or else the attribute itself.
pub fn applied_bodies(attr: &ast::Attr) -> Vec<String> {
    match attr.meta() {
        Some(meta @ ast::Meta::CfgAttrMeta(_)) => {
            let mut bodies = Vec::new();
            push_applied(&meta, &mut bodies);
            bodies
        }
        _ => vec![attr_body(attr)],
    }
}

fn push_applied(meta: &ast::Meta, bodies: &mut Vec<String>) {
    match meta {
        ast::Meta::CfgAttrMeta(list) => {
            for inner in list.metas() {
                push_applied(&inner, bodies);
            }
        }
        _ => bodies.push(compact(meta.syntax())),
    }
}

pub fn classify(body: &str) -> AttrClass {
    if let Some(condition) = body.strip_prefix("cfg(") {
        let condition = condition.strip_suffix(')').unwrap_or(condition);
        return if only_in_tests(condition) {
            AttrClass::Test
        } else {
            AttrClass::Cfg
        };
    }
    if let Some(inner) = body.strip_prefix("cfg_attr(") {
        let inner = inner.strip_suffix(')').unwrap_or(inner);
        let parts = split_list(inner);
        return match parts.split_first() {
            Some((condition, attrs))
                if only_in_tests(condition) && attrs.iter().any(|attr| is_test_attribute(attr)) =>
            {
                AttrClass::Test
            }
            _ => AttrClass::Other,
        };
    }
    if is_test_attribute(body) {
        return AttrClass::Test;
    }
    AttrClass::Other
}

/// True for an attribute that makes a test out of a function. The list holds the
/// test macros of the wider ecosystem, also with a path before the name, for
/// example `#[tokio::test]`. The name `bench` is a test only as the built-in
/// attribute, see [`is_bench_attribute`].
pub fn is_test_attribute(body: &str) -> bool {
    const NAMES: [&str; 4] = ["test", "rstest", "test_case", "quickcheck"];
    let name = body.split('(').next().unwrap_or(body);
    let last = name.rsplit("::").next().unwrap_or(name);
    NAMES.contains(&last) || is_bench_attribute(name)
}

/// True for the path of the built-in bench attribute: `bench` or
/// `test::bench`. An attribute macro of another crate with the name `bench`,
/// for example `#[gpui::bench]`, can expand to production code, so it is not a
/// test attribute.
pub fn is_bench_attribute(path: &str) -> bool {
    matches!(path.trim_start_matches("::"), "bench" | "test::bench")
}

/// True when a `cfg` condition with no whitespace can only hold in a test build.
pub fn only_in_tests(condition: &str) -> bool {
    if matches!(condition, "test" | "doctest") {
        return true;
    }
    if let Some(list) = condition
        .strip_prefix("all(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return split_list(list).iter().any(|part| only_in_tests(part));
    }
    if let Some(list) = condition
        .strip_prefix("any(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let parts = split_list(list);
        return !parts.is_empty() && parts.iter().all(|part| only_in_tests(part));
    }
    false
}

/// True when a `cfg` condition with no whitespace can only hold when rustdoc
/// collects the doc tests: `doctest`, `all(..)` with such a part, or `any(..)`
/// with only such parts.
pub fn only_in_doc_tests(condition: &str) -> bool {
    let parts = |name: &str| {
        let list = condition.strip_prefix(name)?.strip_suffix(')')?;
        Some(split_list(list))
    };
    condition == "doctest"
        || parts("all(").is_some_and(|parts| parts.into_iter().any(only_in_doc_tests))
        || parts("any(")
            .is_some_and(|parts| !parts.is_empty() && parts.into_iter().all(only_in_doc_tests))
}

/// The value of a `cfg` condition with no whitespace in a build with all
/// features and with tests, or `None` when it depends on the target or on
/// another setting. `--precise` mode loads the workspace with those settings.
pub fn cfg_value_all_features(condition: &str) -> Option<bool> {
    if condition.starts_with("feature=") || matches!(condition, "test" | "debug_assertions") {
        return Some(true);
    }
    let list = |prefix: &str| {
        condition
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(')'))
            .map(|inner| {
                split_list(inner)
                    .into_iter()
                    .map(cfg_value_all_features)
                    .collect::<Vec<_>>()
            })
    };
    if let Some(values) = list("all(") {
        if values.contains(&Some(false)) {
            return Some(false);
        }
        return values
            .iter()
            .all(|value| *value == Some(true))
            .then_some(true);
    }
    if let Some(values) = list("any(") {
        if values.contains(&Some(true)) {
            return Some(true);
        }
        return values
            .iter()
            .all(|value| *value == Some(false))
            .then_some(false);
    }
    if let Some(inner) = condition
        .strip_prefix("not(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return cfg_value_all_features(inner).map(|value| !value);
    }
    None
}

/// Splits a comma list at the top level of its parentheses and square brackets.
pub fn split_list(text: &str) -> Vec<&str> {
    let (mut parts, mut depth, mut start) = (Vec::new(), 0_u32, 0);
    for (at, c) in text.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&text[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    if start < text.len() {
        parts.push(&text[start..]);
    }
    parts
}

/// The value of a `cfg` condition with no whitespace in every build, or
/// `None` when a build setting decides it. Only constant forms have a value,
/// for example `any()`, `all()`, `true` and `not(any())`.
pub fn cfg_constant(condition: &str) -> Option<bool> {
    match condition {
        "true" => return Some(true),
        "false" => return Some(false),
        _ => {}
    }
    let list = |prefix: &str| {
        condition
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(')'))
            .map(|inner| {
                split_list(inner)
                    .into_iter()
                    .map(cfg_constant)
                    .collect::<Vec<_>>()
            })
    };
    if let Some(values) = list("all(") {
        if values.contains(&Some(false)) {
            return Some(false);
        }
        return values
            .iter()
            .all(|value| *value == Some(true))
            .then_some(true);
    }
    if let Some(values) = list("any(") {
        if values.contains(&Some(true)) {
            return Some(true);
        }
        return values
            .iter()
            .all(|value| *value == Some(false))
            .then_some(false);
    }
    if let Some(inner) = condition
        .strip_prefix("not(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return cfg_constant(inner).map(|value| !value);
    }
    None
}

/// The value of a `path = ".."` meta. The parser reads each string form, also
/// a raw string, and the value has its escapes resolved like rustc does.
fn path_value(meta: &ast::Meta) -> Option<String> {
    let ast::Meta::KeyValueMeta(pair) = meta else {
        return None;
    };
    let key = pair.path()?;
    if key.qualifier().is_some() || key.segment()?.name_ref()?.text() != "path" {
        return None;
    }
    let ast::Expr::Literal(literal) = pair.expr()? else {
        return None;
    };
    let string = ast::String::cast(literal.token())?;
    string.value().ok().map(std::borrow::Cow::into_owned)
}

/// The tokens of a node in the one form that the ids of findings use: no
/// whitespace, no comments and no trailing commas.
pub fn token_text(node: &SyntaxNode) -> String {
    let tokens = node
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token);
    join_tokens(&tokens.collect::<Vec<_>>(), SyntaxToken::text)
}

/// The form of [`token_text`] for a list of tokens. `text` gives the text of a
/// token.
pub fn join_tokens(tokens: &[SyntaxToken], text: impl Fn(&SyntaxToken) -> &str) -> String {
    let mut joined = String::new();
    let mut tokens = tokens
        .iter()
        .filter(|token| !token.kind().is_trivia())
        .peekable();
    while let Some(token) = tokens.next() {
        let next = tokens.peek().map(|next| next.kind());
        let is_trailing = token.kind() == SyntaxKind::COMMA
            && matches!(
                next,
                Some(
                    SyntaxKind::R_PAREN
                        | SyntaxKind::R_BRACK
                        | SyntaxKind::R_CURLY
                        | SyntaxKind::R_ANGLE
                )
            );
        if !is_trailing {
            joined.push_str(text(token));
            joined.push(' ');
        }
    }
    joined
}

/// The text of a node without whitespace.
fn compact(node: &SyntaxNode) -> String {
    node.text()
        .to_string()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// One file that a `mod name;` declaration can load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleFile {
    /// The value of a `path` attribute, or `None` for the default file of the name.
    pub path: Option<String>,
    /// True when a `cfg_attr` condition decides whether the build loads the file.
    pub under_cfg: bool,
    /// True when a build with all features and tests can load a different file.
    pub cfg_off: bool,
    /// True when only a test build can load the file, for example with
    /// `cfg_attr(test, path = "mock.rs")`.
    pub test_only: bool,
}

impl ModuleFile {
    /// The default file of a name, with no `cfg` attribute.
    pub const fn plain() -> Self {
        Self {
            path: None,
            under_cfg: false,
            cfg_off: false,
            test_only: false,
        }
    }

    /// `other`, with the flags of both files.
    pub fn join(&self, other: &Self) -> Self {
        Self {
            path: other.path.clone(),
            under_cfg: self.under_cfg || other.under_cfg,
            cfg_off: self.cfg_off || other.cfg_off,
            test_only: self.test_only || other.test_only,
        }
    }
}

/// The files that a `mod name;` declaration can load.
///
/// The first file comes from a plain `#[path]` attribute, or it is the default
/// file of the name. Each `path` in a `cfg_attr` attribute adds one file. The
/// syntax does not tell which condition holds, so each file is a candidate.
/// A condition that is false in every build, for example `any()`, adds no
/// file. A condition that is true in every build, for example `all()`, acts
/// as a plain `#[path]` attribute. rustc uses the first `path` attribute, so a
/// later one adds no file. On an inline module, each value is a folder for
/// the nested modules.
pub fn module_files(module: &ast::Module) -> Vec<ModuleFile> {
    let (plain, conditional) = module_paths(module, compact);
    let first_off = conditional
        .iter()
        .any(|(_, condition)| cfg_value_all_features(condition) != Some(false));
    let mut files = vec![ModuleFile {
        path: plain,
        under_cfg: !conditional.is_empty(),
        cfg_off: first_off,
        test_only: false,
    }];
    files.extend(conditional.into_iter().map(|(path, condition)| ModuleFile {
        path: Some(path),
        under_cfg: true,
        cfg_off: cfg_value_all_features(&condition) != Some(true),
        test_only: only_in_tests(&condition),
    }));
    files
}

/// The plain `path` value of a module, and each value of a `cfg_attr` with its
/// condition, in the order of [`module_files`]. `text_of` writes a condition.
pub fn module_paths(
    module: &ast::Module,
    text_of: fn(&SyntaxNode) -> String,
) -> (Option<String>, Vec<(String, String)>) {
    let mut plain = None;
    let mut conditional = Vec::new();
    for meta in module.attrs().filter_map(|attr| attr.meta()) {
        if plain.is_none() {
            plain = path_value(&meta);
        }
        let mut found = Vec::new();
        cfg_attr_paths(&meta, None, text_of, &mut found);
        for (path, condition) in found {
            match cfg_constant(&condition) {
                Some(false) => {}
                Some(true) => {
                    plain.get_or_insert(path);
                }
                None => conditional.push((path, condition)),
            }
        }
    }
    (plain, conditional)
}

/// True for a `mod name;` item whose file depends on a `cfg_attr` path, on the
/// item or on an inline module around it.
pub fn selects_file(node: &SyntaxNode) -> bool {
    ast::Module::cast(node.clone()).is_some_and(|module| module.item_list().is_none())
        && node
            .ancestors()
            .filter_map(ast::Module::cast)
            .any(|module| module_files(&module).len() > 1)
}

/// Collects each `path` value of a `cfg_attr` meta with its condition, without
/// whitespace. A nested `cfg_attr` joins its condition to `outer`.
fn cfg_attr_paths(
    meta: &ast::Meta,
    outer: Option<&str>,
    text_of: fn(&SyntaxNode) -> String,
    into: &mut Vec<(String, String)>,
) {
    let ast::Meta::CfgAttrMeta(cfg_attr) = meta else {
        return;
    };
    let Some(predicate) = cfg_attr.cfg_predicate() else {
        return;
    };
    let condition = text_of(predicate.syntax());
    let condition = outer.map_or_else(
        || condition.clone(),
        |outer| format!("all({outer},{condition})"),
    );
    for inner in cfg_attr.metas() {
        match path_value(&inner) {
            Some(path) => into.push((path, condition.clone())),
            None => cfg_attr_paths(&inner, Some(&condition), text_of, into),
        }
    }
}

/// The text of a name, without a `r#` prefix.
pub fn plain_name(name: &ast::Name) -> String {
    let text = name.syntax().text().to_string();
    text.strip_prefix("r#")
        .map_or_else(|| text.clone(), str::to_owned)
}

/// The path of the innermost item, field or variant around a node in its file,
/// for example `store::Store for Disk::open`. It has each `cfg` condition on the
/// way, for example `cfg(unix)::open`, because two items can have one name in two
/// builds. A new format of the code does not change the path.
pub fn item_path(node: &SyntaxNode) -> String {
    let mut parts: Vec<String> = node
        .ancestors()
        .flat_map(|node| part(&node).into_iter().chain(conditions(&node)))
        .collect();
    parts.reverse();
    parts.join("::")
}

/// The `cfg` conditions of a node, also those that a `cfg_attr` can add.
fn conditions(node: &SyntaxNode) -> impl Iterator<Item = String> + use<> {
    let attrs = ast::AnyHasAttrs::cast(node.clone()).map(|owner| owner.attrs());
    let metas = attrs.into_iter().flatten().filter_map(|attr| attr.meta());
    metas.filter_map(|meta| condition(&meta))
}

fn condition(meta: &ast::Meta) -> Option<String> {
    match meta {
        ast::Meta::CfgMeta(cfg) => Some(token_text(cfg.syntax())),
        ast::Meta::CfgAttrMeta(list) => {
            let when = token_text(list.cfg_predicate()?.syntax());
            let inner: Vec<String> = list.metas().filter_map(|meta| condition(&meta)).collect();
            (!inner.is_empty()).then(|| format!("cfg_attr({when}, {})", inner.join(", ")))
        }
        _ => None,
    }
}

/// The part of a path that an item, a field or a variant gives. An import has
/// its tree, and a field with no name has its position.
fn part(node: &SyntaxNode) -> Option<String> {
    if let Some(field) = ast::TupleField::cast(node.clone()) {
        let before = field.syntax().siblings(Direction::Prev).skip(1);
        let position = before.filter_map(ast::TupleField::cast).count();
        return Some(position.to_string());
    }
    if let Some(field) = ast::RecordField::cast(node.clone()) {
        return field.name().map(|name| plain_name(&name));
    }
    if let Some(variant) = ast::Variant::cast(node.clone()) {
        return variant.name().map(|name| plain_name(&name));
    }
    match ast::Item::cast(node.clone())? {
        ast::Item::Impl(item) => {
            let types = [item.trait_(), item.self_ty()].into_iter().flatten();
            let types: Vec<String> = types.map(|ty| token_text(ty.syntax())).collect();
            Some(types.join(" for "))
        }
        ast::Item::Use(item) => Some(format!("use {}", token_text(item.use_tree()?.syntax()))),
        ast::Item::ExternCrate(item) => Some(format!("extern crate {}", item.name_ref()?.text())),
        item => Some(plain_name(
            &ast::AnyHasName::cast(item.syntax().clone())?.name()?,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::{ModuleFile, cfg_constant, cfg_value_all_features, module_files};
    use ra_ap_syntax::AstNode;
    use ra_ap_syntax::ast;

    fn files_of(text: &str) -> Vec<ModuleFile> {
        let file = ast::SourceFile::parse(text, ra_ap_syntax::Edition::Edition2024).tree();
        let Some(module) = file.syntax().descendants().find_map(ast::Module::cast) else {
            panic!("a module declaration");
        };
        module_files(&module)
    }

    fn entry(path: Option<&str>, under_cfg: bool, cfg_off: bool) -> ModuleFile {
        ModuleFile {
            path: path.map(str::to_owned),
            under_cfg,
            cfg_off,
            test_only: false,
        }
    }

    fn test_entry(path: &str, cfg_off: bool) -> ModuleFile {
        ModuleFile {
            test_only: true,
            ..entry(Some(path), true, cfg_off)
        }
    }

    #[test]
    fn a_plain_declaration_loads_one_file() {
        assert_eq!(files_of("mod a;"), [entry(None, false, false)]);
        assert_eq!(
            files_of("#[path = \"x.rs\"] mod a;"),
            [entry(Some("x.rs"), false, false)]
        );
    }

    #[test]
    fn each_cfg_attr_path_is_a_file_with_its_condition() {
        assert_eq!(
            files_of(
                "#[cfg_attr(feature = \"f\", path = \"on.rs\")]\n\
                 #[cfg_attr(not(feature = \"f\"), path = \"off.rs\")]\n\
                 #[cfg_attr(unix, doc = \"x\", cfg_attr(test, path = \"nested.rs\"))]\nmod a;"
            ),
            [
                entry(None, true, true),
                entry(Some("on.rs"), true, false),
                entry(Some("off.rs"), true, true),
                test_entry("nested.rs", true),
            ]
        );
        assert_eq!(
            files_of("#[cfg_attr(test, path = \"mock.rs\")] mod a;"),
            [entry(None, true, true), test_entry("mock.rs", false)]
        );
        assert_eq!(
            files_of("#[cfg_attr(not(feature = \"f\"), path = \"off.rs\")] mod a;"),
            [entry(None, true, false), entry(Some("off.rs"), true, true)]
        );
    }

    #[test]
    fn a_raw_or_escaped_path_literal_gives_its_value() {
        assert_eq!(
            files_of("#[path = r\"plat/raw.rs\"] mod a;"),
            [entry(Some("plat/raw.rs"), false, false)]
        );
        assert_eq!(
            files_of("#[cfg_attr(unix, path = r#\"plat/raw.rs\"#)] mod a;"),
            [
                entry(None, true, true),
                entry(Some("plat/raw.rs"), true, true)
            ]
        );
        assert_eq!(
            files_of("#[path = \"plat\\\\win.rs\"] mod a;"),
            [entry(Some("plat\\win.rs"), false, false)]
        );
        assert_eq!(
            files_of("#[path = \"es\\u{63}.rs\"] mod a;"),
            [entry(Some("esc.rs"), false, false)]
        );
        // Only the key `path` names a file.
        assert_eq!(
            files_of("#[doc = \"x.rs\"] #[a::path = \"y.rs\"] mod a;"),
            [entry(None, false, false)]
        );
    }

    #[test]
    fn a_condition_that_no_build_makes_true_loads_no_file() {
        for never in ["any()", "not(all())", "false", "all(unix,any())"] {
            assert_eq!(
                files_of(&format!("#[cfg_attr({never}, path = \"x.rs\")] mod a;")),
                [entry(None, false, false)],
                "{never}"
            );
        }
        // `not(feature = "f")` is false only with all features, so the file stays.
        assert_eq!(
            files_of("#[cfg_attr(any(not(feature = \"f\")), path = \"x.rs\")] mod a;"),
            [entry(None, true, false), entry(Some("x.rs"), true, true)]
        );
    }

    #[test]
    fn a_condition_that_each_build_makes_true_replaces_the_default_file() {
        for always in ["all()", "not(any())", "true", "any(unix,all())"] {
            assert_eq!(
                files_of(&format!("#[cfg_attr({always}, path = \"x.rs\")] mod a;")),
                [entry(Some("x.rs"), false, false)],
                "{always}"
            );
        }
        // rustc uses the first `path` attribute, so a later one loads no file.
        assert_eq!(
            files_of("#[path = \"p.rs\"] #[cfg_attr(all(), path = \"x.rs\")] mod a;"),
            [entry(Some("p.rs"), false, false)]
        );
        // An earlier condition that a build setting decides can still win.
        assert_eq!(
            files_of(
                "#[cfg_attr(unix, path = \"u.rs\")] #[cfg_attr(all(), path = \"x.rs\")] mod a;"
            ),
            [
                entry(Some("x.rs"), true, true),
                entry(Some("u.rs"), true, true)
            ]
        );
    }

    #[test]
    fn a_constant_cfg_has_a_value_and_a_setting_has_none() {
        assert_eq!(cfg_constant("any()"), Some(false));
        assert_eq!(cfg_constant("all()"), Some(true));
        assert_eq!(cfg_constant("not(any())"), Some(true));
        assert_eq!(cfg_constant("any(unix,all())"), Some(true));
        assert_eq!(cfg_constant("all(unix,false)"), Some(false));
        assert_eq!(cfg_constant("unix"), None);
        assert_eq!(cfg_constant("not(feature=\"f\")"), None);
        assert_eq!(cfg_constant("any(unix,any())"), None);
    }

    #[test]
    fn a_cfg_is_on_only_when_features_and_tests_decide_it() {
        assert_eq!(cfg_value_all_features("feature=\"a\""), Some(true));
        assert_eq!(
            cfg_value_all_features("all(test,feature=\"a\")"),
            Some(true)
        );
        assert_eq!(cfg_value_all_features("not(feature=\"a\")"), Some(false));
        assert_eq!(
            cfg_value_all_features("any(windows,feature=\"a\")"),
            Some(true)
        );
        assert_eq!(cfg_value_all_features("all(windows,feature=\"a\")"), None);
        assert_eq!(cfg_value_all_features("target_os=\"none\""), None);
        assert_eq!(cfg_value_all_features("not(windows)"), None);
    }
}
