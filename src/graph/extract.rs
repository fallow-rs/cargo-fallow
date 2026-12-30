//! The facts of one source file: items, imports and references.
//!
//! The walk reads the syntax tree once, in preorder. A stack of frames holds
//! the context of each node: the inline module, the item that owns the code,
//! the `impl` block, a function body and test code. The facts are plain data,
//! because the syntax tree cannot leave the sized stack of the parse.

use ra_ap_syntax::ast::{self, HasAttrs, HasName, HasVisibility, VisibilityKind};
use ra_ap_syntax::{AstNode, AstToken, SyntaxKind, SyntaxNode, TextSize, WalkEvent};

use crate::attrs::{
    AttrClass, applied_bodies, attr_body, attributes_of, plain_name, start_after_comments,
};
use crate::graph::ImportScope;
use crate::graph::extern_names::{ExternName, declared_names};
use crate::graph::item_attrs::{UnknownAttrs, allows_dead, is_builtin_attribute, read_attribute};
use crate::graph::shared_list::SharedList;
use crate::graph::tokens::{
    OUTPUT_MACROS, TokenPath, WRITE_METHOD, calls_write_fmt, paths_in_attribute_strings,
    paths_in_code, paths_in_tree, rust_code_blocks_at,
};
use crate::graph::use_tree::{flatten_use, leaf_name_offset, path_conditions};
use crate::macro_modules::{
    DefinedModules, automod_visibility, folders, token_declarations, token_modules, token_uses,
};
use crate::modules::ModuleDecl;
use crate::parse::{Edition, ParseOutcome, with_parsed};

/// The kind of an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ItemKind {
    /// A module.
    Module,
    /// A free function.
    Function,
    /// A function in an `impl` or `trait` block.
    Method,
    /// A constant in an `impl` or `trait` block.
    AssocConst,
    /// A type in an `impl` or `trait` block.
    AssocType,
    /// A struct.
    Struct,
    /// An enum.
    Enum,
    /// A union.
    Union,
    /// A trait.
    Trait,
    /// A type alias.
    TypeAlias,
    /// A constant.
    Const,
    /// A static.
    Static,
    /// A field of a struct, a union or an enum variant.
    Field,
    /// An enum variant.
    Variant,
    /// A `use` item with one name.
    Use,
    /// A `macro_rules!` or `macro` definition.
    Macro,
    /// An `impl` block.
    Impl,
}

impl ItemKind {
    /// The name in the report. The names are the same as in hawk.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Module => "module",
            Self::Function => "function",
            Self::Method => "method",
            Self::AssocConst => "associated_const",
            Self::AssocType => "associated_type",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Union => "union",
            Self::Trait => "trait",
            Self::TypeAlias => "type_alias",
            Self::Const => "const",
            Self::Static => "static",
            Self::Field => "field",
            Self::Variant => "variant",
            Self::Use => "reexport",
            Self::Macro => "macro",
            Self::Impl => "impl",
        }
    }
}

/// The written visibility of an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vis {
    /// No visibility keyword.
    Private,
    /// `pub`.
    Public,
    /// `pub(crate)`.
    Crate,
    /// `pub(super)`.
    Super,
    /// `pub(self)` or `pub(in path)`.
    In(Vec<String>),
}

impl Vis {
    /// True for `pub(crate)`, `pub(super)` and `pub(in path)`.
    pub const fn is_restricted(&self) -> bool {
        matches!(self, Self::Crate | Self::Super | Self::In(_))
    }
}

/// Attributes and other facts that make an item a root of the liveness walk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ItemFlags {
    /// `#[test]`, the built-in `#[bench]` and the test macros of the wider
    /// ecosystem.
    pub test_fn: bool,
    /// `#[no_mangle]`, `#[export_name]` or `#[used]`.
    pub external: bool,
    /// `#[allow(dead_code)]` or `#[expect(dead_code)]`.
    pub allow_dead: bool,
    /// `#[macro_export]`.
    pub macro_export: bool,
    /// A `#[derive]` attribute is on the item.
    pub derive: bool,
    /// A derive that is not in the standard library is on the item. Only such
    /// a derive can declare helper attributes, for example `#[serde(..)]`.
    pub helper_derive: bool,
    /// The same as `helper_derive`, for a derive inside `cfg_attr`. A build can
    /// leave it out.
    pub cfg_helper_derive: bool,
    /// The item is a struct or an enum variant with named fields in braces. It
    /// has no constructor in the value namespace.
    pub record: bool,
    /// The item is in an `impl Trait for Type` block.
    pub trait_impl: bool,
    /// The item is in a `trait` block.
    pub trait_item: bool,
    /// The item is a proc-macro entry point.
    pub proc_macro: bool,
    /// An attribute macro is on the item, for example `#[wasm_bindgen]`. Its
    /// output can use the item from any place.
    pub attr_macro: bool,
    /// The item is a `mod` item that a macro call declares. The macro can need
    /// its visibility.
    pub in_macro: bool,
}

/// A range of text, with one-based lines and columns in characters. The end
/// is the position after the last character.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// The line of the first character.
    pub line: u32,
    /// The column of the first character.
    pub column: u32,
    /// The line of the end.
    pub end_line: u32,
    /// The column of the end.
    pub end_column: u32,
}

/// One item of a file.
#[derive(Debug, Clone)]
pub struct RawItem {
    /// The name. A tuple field has its index as name.
    pub name: String,
    /// The kind.
    pub kind: ItemKind,
    /// The written visibility.
    pub vis: Vis,
    /// The inline modules around the item, outermost first.
    pub inline: SharedList,
    /// The index of the enclosing item: the struct of a field, the enum of a
    /// variant, the `impl` or `trait` block of a method.
    pub parent: Option<usize>,
    /// The self type path of an `impl` block.
    pub impl_self: Option<Vec<String>>,
    /// The trait path of an `impl Trait for Type` block.
    pub impl_trait: Option<Vec<String>>,
    /// The one-based line of the name.
    pub line: u32,
    /// The one-based column of the name.
    pub column: u32,
    /// The one-based last line of the item.
    pub end_line: u32,
    /// The one-based column after the last character of the item.
    pub end_column: u32,
    /// The written visibility keyword, when the item has one.
    pub vis_span: Option<Span>,
    /// True for a name in a `use` with a `{...}` group. The visibility keyword
    /// applies to each name of the group.
    pub in_use_group: bool,
    /// True when the item exists only in test builds.
    pub test_only: bool,
    /// True when a `cfg` attribute other than a test condition is on the item
    /// or on an enclosing node.
    pub under_cfg: bool,
    /// The `cfg` conditions on the item and on each enclosing node of the
    /// file. See [`cfg_conditions`].
    pub cfg: SharedList,
    /// The root facts.
    pub flags: ItemFlags,
}

/// The name that a `use` item binds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    /// The last segment, or the name after `as`.
    Name(String),
    /// `as _`: the item is in scope only for its trait methods.
    Underscore,
    /// `*`.
    Glob,
}

/// One flat import: `use a::{b, c::*}` gives two.
#[derive(Debug, Clone)]
pub struct RawUse {
    /// The inline modules around the import.
    pub inline: SharedList,
    /// The visibility of the `use` item.
    pub vis: Vis,
    /// The path segments. Keywords stay as text: `crate`, `self`, `super`.
    pub path: Vec<String>,
    /// True when the path starts with `::`.
    pub global: bool,
    /// The binding.
    pub binding: Binding,
    /// The index of the item of a named `pub` re-export.
    pub item: Option<usize>,
    /// The one-based line of the first attribute or keyword of the `use` item.
    /// In macro tokens, it is the line where the call starts.
    pub line: u32,
    /// The `cfg` conditions on the `use` item and on each enclosing node of
    /// the file.
    pub cfg: SharedList,
    /// True for `#[macro_use] extern crate`, which brings the macros of the
    /// crate into scope by one name.
    pub macro_use: bool,
    /// Where the name is in scope.
    pub scope: ImportScope,
}

/// The way that code names something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefKind {
    /// A path in code.
    Path {
        /// The segments.
        segments: Vec<String>,
        /// True when the path starts with `::`.
        global: bool,
    },
    /// A method call `.name(..)`. The receiver type is unknown.
    Method(String),
    /// A field access `.name`. The receiver type is unknown.
    Field(String),
    /// A field in a struct expression or pattern.
    RecordField {
        /// The path of the struct or the variant.
        segments: Vec<String>,
        /// True when the path starts with `::`.
        global: bool,
        /// The field name.
        field: String,
    },
    /// A macro call `name!`.
    Macro(String),
    /// A name in tokens that can be a field or a method.
    Member(String),
    /// A one-name attribute on an item, for example `#[name]`, that is not an
    /// attribute of the compiler. An import can bring an attribute macro with
    /// that name into scope. The name can also be a derive helper.
    Attribute(String),
}

/// Where a reference is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// In the body of a function or the value of a constant.
    Body,
    /// In a signature: parameter and return types, field types, bounds.
    Signature,
    /// A bare identifier in a pattern, which can name a constant, a unit
    /// struct or a unit variant in scope.
    Pattern,
    /// In the tokens of a macro call or a `macro_rules!` body.
    Macro,
    /// In the tokens of a macro call or a macro body that can write a `pub`
    /// item: the tokens have `pub` or a `vis` fragment.
    PublicMacro,
    /// In the tokens of an attribute.
    Attr,
    /// In a code block of the documentation.
    Doc,
    /// In an intra-doc link, for example `` [`path`] ``. rustdoc resolves it
    /// from the module of the doc comment.
    DocLink,
}

/// True when a macro call is in the place of an item: in a file, a module,
/// an `impl` block, a trait or an `extern` block.
fn is_item_position(call: &SyntaxNode) -> bool {
    call.parent().is_some_and(|parent| {
        matches!(
            parent.kind(),
            SyntaxKind::SOURCE_FILE
                | SyntaxKind::ITEM_LIST
                | SyntaxKind::ASSOC_ITEM_LIST
                | SyntaxKind::EXTERN_ITEM_LIST
        )
    })
}

/// True when the attribute of `path` is an outer attribute of an item. Only
/// such an attribute can be an attribute macro.
fn on_item(path: &ast::Path) -> bool {
    path.syntax()
        .ancestors()
        .find_map(ast::Attr::cast)
        .filter(|attr| attr.excl_token().is_none())
        .and_then(|attr| attr.syntax().parent())
        .is_some_and(|owner| {
            ast::Item::can_cast(owner.kind())
                || ast::AssocItem::can_cast(owner.kind())
                || ast::ExternItem::can_cast(owner.kind())
        })
}

/// One reference.
#[derive(Debug, Clone)]
pub struct RawRef {
    /// The inline modules around the reference.
    pub inline: SharedList,
    /// The index of the item that holds the reference.
    pub owner: Option<usize>,
    /// The reference.
    pub kind: RefKind,
    /// Where the reference is.
    pub origin: Origin,
    /// True in test code.
    pub test_only: bool,
    /// True when a `cfg` that can be off in a build with all features and
    /// tests is on an enclosing node.
    pub under_cfg: bool,
    /// The one-based line where the syntax node of the reference starts, after
    /// the comments above it: the path, the method call, the macro call or the
    /// attribute owner. Zero when
    /// the place is not known, for a code block of an included Markdown file.
    pub line: u32,
    /// The `cfg` conditions on each enclosing node of the file.
    pub cfg: SharedList,
    /// True for a name in the tokens of an output macro such as `quote!`,
    /// but not for a `#name` variable.
    pub output: bool,
    /// True for the path of an attribute, for example `#[krate::name]`, and
    /// of a macro call in the place of an item, for example `krate::name!(..);`
    /// in a module. Such a macro writes items that the graph does not see.
    /// A one-name call in the place of an item, for example `name!(..);`,
    /// marks its [`RefKind::Macro`] reference.
    pub invocation: bool,
    /// True for the code of a file that the graph reads only for its
    /// references: an `include!` file or a module file of a macro call. The
    /// graph has no imports of such a file.
    pub included: bool,
}

/// The facts of one file.
#[derive(Debug, Clone, Default)]
pub struct FileFacts {
    /// The items.
    pub items: Vec<RawItem>,
    /// The imports.
    pub uses: Vec<RawUse>,
    /// The references.
    pub refs: Vec<RawRef>,
    /// The `mod name;` declarations, also in test code and in macro calls.
    pub modules: Vec<ModuleDecl>,
    /// One `mod` item and its declaration, both with no real name, for each
    /// module folder of an `automod::dir!` call. The call declares such an item
    /// for each file of the folder.
    pub module_folders: Vec<(RawItem, ModuleDecl)>,
    /// The files that `#[doc = include_str!(..)]` reads, for their code blocks.
    pub doc_includes: Vec<DocPath>,
    /// True when an inner attribute of the file allows the `dead_code` lint.
    pub allow_dead: bool,
    /// The `include!("path")` calls with one string literal.
    pub code_includes: Vec<CodeInclude>,
    /// The files that `#[doc = include_str!(..)]` reads, for their intra-doc
    /// links.
    pub doc_link_includes: Vec<DocInclude>,
    /// The module files that the macro definitions of the file can declare.
    pub defined: DefinedModules,
    /// The module files that a block declares, each with a reference at its
    /// place. The modules are no items of the graph.
    pub block_modules: Vec<(ModuleDecl, RawRef)>,
    /// The names that `extern` blocks declare, each with the inline modules
    /// around it. They are no items of the graph.
    pub extern_names: Vec<(SharedList, ExternName)>,
}

/// The path of a documentation file in an `include_str!` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocPath {
    /// The path in the string literals.
    pub path: String,
    /// True when the path is relative to the folder of the package, through
    /// `env!("CARGO_MANIFEST_DIR")`. Else it is relative to the file with the
    /// attribute.
    pub from_package: bool,
}

/// A documentation file that an item includes. Its intra-doc links resolve
/// from the module of the item.
#[derive(Debug, Clone)]
pub struct DocInclude {
    /// The path of the file.
    pub path: DocPath,
    /// The reference of each link, without its path.
    pub site: RawRef,
}

/// An `include!` call with one string literal: the compiler reads the file
/// relative to the file of the call.
#[derive(Debug, Clone)]
pub struct CodeInclude {
    /// The path in the string literal.
    pub path: String,
    /// The `include` macro reference at the call. The graph uses it when it
    /// cannot read or parse the file.
    pub site: RawRef,
}

/// Reads the facts of one file.
pub fn extract(source: &str, edition: Edition) -> Result<FileFacts, ParseOutcome> {
    extract_and(source, edition, |_, _| ()).map(|(facts, ())| facts)
}

/// Reads the facts of one parsed syntax tree.
pub fn facts_of(file: &ast::SourceFile, text: &str, edition: Edition) -> FileFacts {
    let mut walker = Walker::new(text, edition);
    walker.walk(file.syntax());
    walker.docs(file.syntax());
    walker.facts.allow_dead = inner_allows_dead(file.syntax());
    walker.facts
}

/// The facts of a file, and the result of `also` on the same syntax tree and
/// its text. A second reader of the file then needs no second parse.
pub fn extract_and<T: Send>(
    source: &str,
    edition: Edition,
    also: impl FnOnce(&ast::SourceFile, &str) -> T + Send,
) -> Result<(FileFacts, T), ParseOutcome> {
    with_parsed(source, edition, |file, text| {
        let facts = facts_of(file, text, edition);
        let other = also(file, text);
        (facts, other)
    })
}

/// The documentation code blocks of a Markdown file, as references.
pub fn doc_refs_of_markdown(markdown: &str, edition: Edition) -> Vec<RawRef> {
    doc_refs_at(markdown, edition, 0)
}

/// The documentation code blocks of a Markdown text that starts on `line`,
/// as references on the first code line of each block. A `line` of zero
/// means that the place is not known, and each reference gets zero.
fn doc_refs_at(markdown: &str, edition: Edition, line: u32) -> Vec<RawRef> {
    rust_code_blocks_at(markdown)
        .iter()
        .flat_map(|(first, code)| {
            let at = if line == 0 {
                0
            } else {
                line.saturating_add(*first)
            };
            paths_in_code(code, edition)
                .into_iter()
                .flat_map(move |path| doc_ref(path, at))
        })
        .collect()
}

fn doc_ref(path: TokenPath, line: u32) -> Vec<RawRef> {
    token_ref_kinds(path, false)
        .into_iter()
        .map(|kind| RawRef {
            inline: SharedList::default(),
            owner: None,
            kind,
            origin: Origin::Doc,
            test_only: true,
            under_cfg: false,
            line,
            cfg: SharedList::default(),
            output: false,
            invocation: false,
            included: false,
        })
        .collect()
}

/// Prepares a token path in the output of a proc-macro. Returns `None` for a
/// name that the output defines. Otherwise returns whether the path is
/// output, and a method reference for `#ty::name`.
fn output_path(path: &mut TokenPath, quoted: bool) -> Option<(bool, Option<RefKind>)> {
    let in_output = quoted || path.quoted;
    if in_output && path.defined {
        return None;
    }
    let after_head = in_output && path.interpolated && path.segments.len() > 1;
    if !after_head {
        return Some((in_output && !path.interpolated, None));
    }
    // In `#krate::name`, only `krate` is a variable of the code that builds
    // the tokens. The rest of the path is output.
    path.segments.remove(0);
    path.global = false;
    // The head of `#ty::name` can be a type, so `name` can be an associated
    // function or a method.
    let method = match path.segments.as_slice() {
        [name] => Some(RefKind::Method(name.clone())),
        _ => None,
    };
    Some((true, method))
}

/// The references of one token path: the path, a member reference for a name that can
/// be a field or a method, and a reference to all fields for a struct base.
///
/// In the output tokens of a proc-macro (`output` true), a name in a
/// `::{..}` group, as in `use a::{b, c}`, is no member. A method call
/// `.name(..)` gives a method reference, not a member reference.
fn token_ref_kinds(path: TokenPath, output: bool) -> Vec<RefKind> {
    if let (Some(record), Some(field)) = (path.record, path.segments.first()) {
        return vec![
            RefKind::Path {
                segments: path.segments.clone(),
                global: false,
            },
            RefKind::RecordField {
                segments: record,
                global: path.global,
                field: field.clone(),
            },
        ];
    }
    let call = output && path.call;
    let member = (path.member && !(output && path.grouped))
        .then(|| path.segments.first().cloned())
        .flatten()
        .map(|name| {
            if call {
                RefKind::Method(name)
            } else {
                RefKind::Member(name)
            }
        });
    let spread = path.spread.then(|| RefKind::RecordField {
        segments: path.segments.clone(),
        global: path.global,
        field: ALL_FIELDS.to_owned(),
    });
    let mut kinds = vec![RefKind::Path {
        segments: path.segments,
        global: path.global,
    }];
    kinds.extend(member);
    kinds.extend(spread);
    kinds
}

#[derive(Debug, Clone)]
enum Frame {
    /// An inline module, with the module list outside it.
    Module(SharedList),
    Owner(usize),
    Impl(Option<Vec<String>>),
    Body,
    Test,
    Cfg,
    /// A `cfg` that can be off in a build with all features and tests.
    CfgUnsure,
    /// A node with `cfg` conditions, with the condition list outside it.
    Conditions(SharedList),
    LocalItems,
}

struct Walker<'a> {
    facts: FileFacts,
    lines: Vec<usize>,
    text: &'a str,
    edition: Edition,
    frames: Vec<(SyntaxNode, Frame)>,
    /// The inline modules around the node, outermost first.
    inline: SharedList,
    /// The `cfg` conditions of each enclosing node, outermost first.
    conditions: SharedList,
    /// The start offset of the node that the walk is in.
    cursor: usize,
}

impl<'a> Walker<'a> {
    fn new(text: &'a str, edition: Edition) -> Self {
        let mut lines = vec![0];
        lines.extend(text.match_indices('\n').map(|(at, _)| at + 1));
        Self {
            facts: FileFacts::default(),
            lines,
            text,
            edition,
            frames: Vec::new(),
            inline: SharedList::default(),
            conditions: SharedList::default(),
            cursor: 0,
        }
    }

    fn walk(&mut self, root: &SyntaxNode) {
        for event in root.preorder() {
            match event {
                WalkEvent::Enter(node) => self.enter(&node),
                WalkEvent::Leave(node) => {
                    while let Some((_, frame)) = self.frames.pop_if(|(owner, _)| *owner == node) {
                        match frame {
                            Frame::Module(outer) => self.inline = outer,
                            Frame::Conditions(outer) => self.conditions = outer,
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    fn push(&mut self, node: &SyntaxNode, frame: Frame) {
        self.frames.push((node.clone(), frame));
    }

    fn enter(&mut self, node: &SyntaxNode) {
        self.cursor = usize::from(start_after_comments(node));
        let first_item = self.facts.items.len();
        if let Some(owner) = ast::AnyHasAttrs::cast(node.clone()) {
            self.attr_frames(node, &owner);
        }
        if Self::is_body(node) {
            self.push(node, Frame::Body);
        }
        self.kind_facts(node);
        self.doc_links(node, first_item);
    }

    /// Pushes the frames that the attributes of the node open, and records
    /// the references in the attributes.
    fn attr_frames(&mut self, node: &SyntaxNode, owner: &ast::AnyHasAttrs) {
        match attributes_of(node) {
            AttrClass::Test => self.push(node, Frame::Test),
            AttrClass::Cfg => self.push(node, Frame::Cfg),
            AttrClass::Other => {}
        }
        if cfg_can_be_off(owner) {
            self.push(node, Frame::CfgUnsure);
        }
        let conditions = cfg_conditions(owner);
        if !conditions.is_empty() {
            let inside = self.conditions.extended(&conditions);
            let outer = std::mem::replace(&mut self.conditions, inside);
            self.push(node, Frame::Conditions(outer));
        }
        self.attr_refs(owner);
    }

    /// Reads the facts of the node for its syntax kind.
    fn kind_facts(&mut self, node: &SyntaxNode) {
        match node.kind() {
            SyntaxKind::STMT_LIST => self.push(node, Frame::LocalItems),
            SyntaxKind::USE => self.use_item(node),
            SyntaxKind::EXTERN_CRATE => self.extern_crate(node),
            SyntaxKind::MODULE => self.module(node),
            SyntaxKind::IMPL => self.impl_block(node),
            SyntaxKind::RECORD_FIELD | SyntaxKind::TUPLE_FIELD => self.field(node),
            SyntaxKind::VARIANT => self.variant(node),
            SyntaxKind::PATH => self.path(node),
            SyntaxKind::IDENT_PAT => self.ident_pat(node),
            SyntaxKind::METHOD_CALL_EXPR => self.method_call(node),
            SyntaxKind::FIELD_EXPR => self.field_access(node),
            SyntaxKind::RECORD_EXPR_FIELD | SyntaxKind::RECORD_PAT_FIELD => self.record_field(node),
            SyntaxKind::RECORD_EXPR_FIELD_LIST => self.record_spread(node),
            SyntaxKind::MACRO_CALL => self.macro_call(node),
            SyntaxKind::MACRO_RULES | SyntaxKind::MACRO_DEF => self.macro_def(node),
            SyntaxKind::EXTERN_ITEM_LIST => self.extern_names(node),
            _ => self.plain_item(node),
        }
    }

    /// The intra-doc links of the documentation of the node: its doc comments
    /// and `#[doc]` attributes. For a module, the inner documentation of an
    /// inline module counts too. The item of the node owns the links. The
    /// inner documentation of a file has no owner: the graph gives it to the
    /// `mod` item of the file.
    fn doc_links(&mut self, node: &SyntaxNode, first_item: usize) {
        let file = node.kind() == SyntaxKind::SOURCE_FILE;
        if !file && self.facts.items.len() == first_item {
            return;
        }
        let owner = (!file).then_some(first_item);
        let mut docs = DocText::default();
        self.read_docs(node, &mut docs);
        if let Some(list) = ast::Module::cast(node.clone()).and_then(|module| module.item_list()) {
            self.read_docs(list.syntax(), &mut docs);
        }
        if docs.text.is_empty() && docs.includes.is_empty() {
            return;
        }
        let scopes = self.doc_scopes(node);
        let site = |inline: &SharedList, line: u32, kind: RefKind| RawRef {
            inline: inline.clone(),
            owner,
            kind,
            origin: Origin::DocLink,
            test_only: self.test_only(),
            under_cfg: self.cfg_off(),
            line,
            cfg: self.conditions.clone(),
            output: false,
            invocation: false,
            included: false,
        };
        let self_path = self.doc_self_path(node);
        let mut refs = Vec::new();
        for (index, (mut segments, global)) in crate::graph::doc_links::link_paths(&docs.text) {
            if let Some(self_path) = &self_path
                && segments.first().is_some_and(|first| first == "Self")
            {
                segments.splice(0..1, self_path.iter().cloned());
            }
            let line = docs.lines.get(index).copied().unwrap_or(0);
            for scope in &scopes {
                let kind = RefKind::Path {
                    segments: segments.clone(),
                    global,
                };
                refs.push(site(scope, line, kind));
            }
        }
        let mut includes = Vec::new();
        for (path, line) in docs.includes {
            for scope in &scopes {
                let kind = RefKind::Path {
                    segments: Vec::new(),
                    global: false,
                };
                includes.push(DocInclude {
                    path: path.clone(),
                    site: site(scope, line, kind),
                });
            }
        }
        self.facts.refs.extend(refs);
        self.facts.doc_link_includes.extend(includes);
    }

    /// The inline module paths that the doc links of the node resolve from.
    /// The syntax cannot show if the documentation of a module resolves from
    /// the module or from its parent, so each scope gets the links.
    fn doc_scopes(&self, node: &SyntaxNode) -> Vec<SharedList> {
        let Some(name) = ast::Module::cast(node.clone()).and_then(|module| module.name()) else {
            return vec![self.inline.clone()];
        };
        let here = self.inline.clone();
        match self.frames.last() {
            Some((frame_node, Frame::Module(outer))) if frame_node == node => {
                vec![outer.clone(), here]
            }
            _ => {
                let inside = here.extended(&[plain_name(&name)]);
                vec![here, inside]
            }
        }
    }

    /// The path of `Self` in the doc links of the node: the self type of the
    /// `impl` block, or the documented type. For a field or a variant, the
    /// type is the enclosing item.
    fn doc_self_path(&self, node: &SyntaxNode) -> Option<Vec<String>> {
        self.impl_self().or_else(|| {
            node.ancestors()
                .find(|ancestor| {
                    matches!(
                        ancestor.kind(),
                        SyntaxKind::STRUCT
                            | SyntaxKind::ENUM
                            | SyntaxKind::UNION
                            | SyntaxKind::TRAIT
                    )
                })
                .and_then(ast::AnyHasName::cast)
                .and_then(|item| item.name())
                .map(|name| vec![plain_name(&name)])
        })
    }

    /// Adds the doc comments and the `#[doc]` attributes that are direct
    /// children of the node.
    fn read_docs(&self, node: &SyntaxNode, docs: &mut DocText) {
        for child in node.children() {
            let line = self.line_at(usize::from(child.text_range().start()));
            match child.kind() {
                SyntaxKind::DOC_COMMENT => docs.push(&child.text().to_string(), line),
                SyntaxKind::ATTR => {
                    if let Some(meta) = ast::Attr::cast(child).and_then(|attr| attr.meta()) {
                        doc_meta(meta, line, docs);
                    }
                }
                _ => {}
            }
        }
    }

    /// True for the body of a function or the value of a constant or a static.
    fn is_body(node: &SyntaxNode) -> bool {
        let Some(parent) = node.parent() else {
            return false;
        };
        if let Some(function) = ast::Fn::cast(parent.clone()) {
            return function.body().is_some_and(|body| body.syntax() == node);
        }
        if let Some(constant) = ast::Const::cast(parent.clone()) {
            return constant.body().is_some_and(|body| body.syntax() == node);
        }
        ast::Static::cast(parent)
            .is_some_and(|item| item.body().is_some_and(|body| body.syntax() == node))
    }

    fn test_only(&self) -> bool {
        self.frames
            .iter()
            .any(|(_, frame)| matches!(frame, Frame::Test))
    }

    /// True under a `cfg` that can be off in a build with all features and tests.
    fn cfg_off(&self) -> bool {
        self.frames
            .iter()
            .any(|(_, frame)| matches!(frame, Frame::CfgUnsure))
    }

    fn under_cfg(&self) -> bool {
        self.frames
            .iter()
            .any(|(_, frame)| matches!(frame, Frame::Cfg))
    }

    fn owner(&self) -> Option<usize> {
        self.frames.iter().rev().find_map(|(_, frame)| match frame {
            Frame::Owner(index) => Some(*index),
            _ => None,
        })
    }

    /// True inside a block, where an item is local and not a candidate.
    fn in_local_scope(&self) -> bool {
        self.frames
            .iter()
            .any(|(_, frame)| matches!(frame, Frame::LocalItems))
    }

    fn in_body(&self) -> bool {
        for (_, frame) in self.frames.iter().rev() {
            match frame {
                Frame::Body => return true,
                Frame::Owner(_) => return false,
                _ => {}
            }
        }
        false
    }

    fn impl_self(&self) -> Option<Vec<String>> {
        self.frames
            .iter()
            .rev()
            .find_map(|(_, frame)| match frame {
                Frame::Impl(self_ty) => Some(self_ty.clone()),
                _ => None,
            })?
    }

    /// The one-based line of a byte offset.
    fn line_at(&self, offset: usize) -> u32 {
        let line = self.lines.partition_point(|&start| start <= offset);
        u32::try_from(line).unwrap_or(u32::MAX)
    }

    fn line_col(&self, offset: usize) -> (u32, u32) {
        let line = self.lines.partition_point(|&start| start <= offset);
        let start = self.lines.get(line.saturating_sub(1)).copied().unwrap_or(0);
        let column = self
            .text
            .get(start..offset)
            .map_or(0, |part| part.chars().count());
        (
            u32::try_from(line).unwrap_or(u32::MAX),
            u32::try_from(column + 1).unwrap_or(u32::MAX),
        )
    }

    fn add_item(&mut self, node: &SyntaxNode, name: String, kind: ItemKind, vis: Vis) -> usize {
        let name_offset = node
            .children()
            .find(|child| child.kind() == SyntaxKind::NAME)
            .map_or_else(
                || start_after_comments(node),
                |child| child.text_range().start(),
            );
        self.add_item_at(node, usize::from(name_offset), name, kind, vis)
    }

    /// Adds an item with its name at `name_offset`.
    fn add_item_at(
        &mut self,
        node: &SyntaxNode,
        name_offset: usize,
        name: String,
        kind: ItemKind,
        vis: Vis,
    ) -> usize {
        let (line, column) = self.line_col(name_offset);
        let (end_line, end_column) = self.line_col(usize::from(node.text_range().end()));
        let vis_span = ast::AnyHasVisibility::cast(node.clone())
            .and_then(|owner| owner.visibility())
            .map(|keyword| {
                let range = keyword.syntax().text_range();
                let (line, column) = self.line_col(usize::from(range.start()));
                let (end_line, end_column) = self.line_col(usize::from(range.end()));
                Span {
                    line,
                    column,
                    end_line,
                    end_column,
                }
            });
        let flags = self.flags_of(node);
        let parent = self.owner();
        let index = self.facts.items.len();
        self.facts.items.push(RawItem {
            name,
            kind,
            vis,
            inline: self.inline.clone(),
            parent,
            impl_self: None,
            impl_trait: None,
            line,
            column,
            end_line,
            end_column,
            vis_span,
            in_use_group: ast::Use::cast(node.clone())
                .and_then(|item| item.use_tree())
                .is_some_and(|tree| tree.use_tree_list().is_some()),
            test_only: self.test_only(),
            under_cfg: self.under_cfg(),
            cfg: self.conditions.clone(),
            flags,
        });
        index
    }

    fn flags_of(&self, node: &SyntaxNode) -> ItemFlags {
        let mut flags = ItemFlags {
            record: ast::Struct::cast(node.clone()).is_some_and(|item| {
                matches!(item.field_list(), Some(ast::FieldList::RecordFieldList(_)))
            }) || ast::Variant::cast(node.clone()).is_some_and(|item| {
                matches!(item.field_list(), Some(ast::FieldList::RecordFieldList(_)))
            }),
            ..ItemFlags::default()
        };
        let mut unknown = UnknownAttrs::default();
        for attr in ast::AnyHasAttrs::cast(node.clone())
            .into_iter()
            .flat_map(|owner| owner.attrs())
        {
            let own = attr_body(&attr);
            flags.test_fn |= crate::attrs::is_test_attribute(&own);
            let conditional = own.starts_with("cfg_attr(");
            for body in applied_bodies(&attr) {
                read_attribute(&body, conditional, &mut flags, &mut unknown);
            }
        }
        // A derive helper such as `#[serde(..)]` needs a derive on the item or
        // on its parent, so it cannot be on a function, a module or an `impl`.
        let can_have_helpers = matches!(
            node.kind(),
            SyntaxKind::STRUCT
                | SyntaxKind::ENUM
                | SyntaxKind::UNION
                | SyntaxKind::RECORD_FIELD
                | SyntaxKind::TUPLE_FIELD
                | SyntaxKind::VARIANT
        );
        let parent = self
            .owner()
            .map_or_default(|parent| self.facts.items[parent].flags);
        flags.attr_macro = unknown.has_macro(can_have_helpers, &flags, &parent);
        if let Some(list) = ast::Module::cast(node.clone()).and_then(|module| module.item_list()) {
            flags.allow_dead |= inner_allows_dead(list.syntax());
        }
        for (_, frame) in self.frames.iter().rev() {
            if let Frame::Owner(index) = frame {
                let parent = &self.facts.items[*index];
                flags.trait_impl |= parent.kind == ItemKind::Impl && parent.impl_trait.is_some();
                flags.trait_item |= parent.kind == ItemKind::Trait;
                break;
            }
        }
        flags
    }

    /// The names that an `extern` block declares.
    fn extern_names(&mut self, list: &SyntaxNode) {
        if self.in_local_scope() {
            return;
        }
        for declared in declared_names(list, &self.conditions) {
            let inline = self.inline.clone();
            self.facts.extern_names.push((inline, declared));
        }
    }

    fn plain_item(&mut self, node: &SyntaxNode) {
        if self.in_local_scope() {
            return;
        }
        let in_assoc = match node.parent().map(|parent| parent.kind()) {
            Some(SyntaxKind::SOURCE_FILE | SyntaxKind::ITEM_LIST) => false,
            Some(SyntaxKind::ASSOC_ITEM_LIST) => true,
            _ => return,
        };
        let kind = match node.kind() {
            SyntaxKind::FN if in_assoc => ItemKind::Method,
            SyntaxKind::FN => ItemKind::Function,
            SyntaxKind::CONST if in_assoc => ItemKind::AssocConst,
            SyntaxKind::CONST => ItemKind::Const,
            SyntaxKind::TYPE_ALIAS if in_assoc => ItemKind::AssocType,
            SyntaxKind::TYPE_ALIAS => ItemKind::TypeAlias,
            SyntaxKind::STRUCT => ItemKind::Struct,
            SyntaxKind::ENUM => ItemKind::Enum,
            SyntaxKind::UNION => ItemKind::Union,
            SyntaxKind::TRAIT => ItemKind::Trait,
            SyntaxKind::STATIC => ItemKind::Static,
            _ => return,
        };
        let Some(named) = ast::AnyHasName::cast(node.clone()) else {
            return;
        };
        let Some(name) = named.name() else {
            return;
        };
        let vis = vis_of(node);
        let index = self.add_item(node, plain_name(&name), kind, vis);
        self.push(node, Frame::Owner(index));
    }

    fn module(&mut self, node: &SyntaxNode) {
        let Some(module) = ast::Module::cast(node.clone()) else {
            return;
        };
        let Some(name) = module.name() else {
            return;
        };
        let name = plain_name(&name);
        if self.in_local_scope() {
            if module.item_list().is_none() {
                self.block_module(name, &module);
            }
            return;
        }
        self.add_item(node, name.clone(), ItemKind::Module, vis_of(node));
        if module.item_list().is_some() {
            let inside = self.inline.extended(&[name]);
            let outer = std::mem::replace(&mut self.inline, inside);
            self.push(node, Frame::Module(outer));
            return;
        }
        let decl = self.declaration(name);
        self.facts.modules.extend(decl.for_module(&module));
    }

    /// A module declaration in the current context.
    fn declaration(&self, name: String) -> ModuleDecl {
        ModuleDecl {
            name,
            inline_path: self.inline.to_vec(),
            inline_folder: None,
            path_attr: None,
            under_cfg: self.under_cfg(),
            cfg_off: self.cfg_off(),
            test_only: self.test_only(),
        }
    }

    /// Adds the files of a `mod name;` item in a block. The place is a
    /// reference in the item that holds the block.
    fn block_module(&mut self, name: String, module: &ast::Module) {
        let decls = self.declaration(name.clone()).for_module(module);
        let segments = vec![name];
        let global = false;
        self.add_ref(RefKind::Path { segments, global }, Origin::Body);
        if let Some(place) = self.facts.refs.pop() {
            let files = decls.into_iter().map(|decl| (decl, place.clone()));
            self.facts.block_modules.extend(files);
        }
    }

    fn impl_block(&mut self, node: &SyntaxNode) {
        let Some(block) = ast::Impl::cast(node.clone()) else {
            return;
        };
        let self_ty = block.self_ty().and_then(|ty| type_path(&ty));
        let trait_ty = block.trait_().and_then(|ty| type_path(&ty));
        if self.in_local_scope() {
            self.push(node, Frame::Impl(self_ty));
            return;
        }
        let index = self.add_item(node, String::new(), ItemKind::Impl, Vis::Private);
        self.facts.items[index].impl_self.clone_from(&self_ty);
        self.facts.items[index].impl_trait = trait_ty;
        self.push(node, Frame::Impl(self_ty));
        self.push(node, Frame::Owner(index));
    }

    fn field(&mut self, node: &SyntaxNode) {
        if self.in_local_scope() || self.owner().is_none() {
            return;
        }
        let name = match ast::RecordField::cast(node.clone()) {
            Some(field) => match field.name() {
                Some(name) => plain_name(&name),
                None => return,
            },
            None => node.parent().map_or_default(|list| {
                list.children()
                    .take_while(|child| child != node)
                    .count()
                    .to_string()
            }),
        };
        let index = self.add_item(node, name, ItemKind::Field, vis_of(node));
        self.push(node, Frame::Owner(index));
    }

    fn variant(&mut self, node: &SyntaxNode) {
        if self.in_local_scope() || self.owner().is_none() {
            return;
        }
        let Some(name) = ast::Variant::cast(node.clone()).and_then(|variant| variant.name()) else {
            return;
        };
        let index = self.add_item(node, plain_name(&name), ItemKind::Variant, Vis::Public);
        self.push(node, Frame::Owner(index));
    }

    fn use_item(&mut self, node: &SyntaxNode) {
        let Some(item) = ast::Use::cast(node.clone()) else {
            return;
        };
        let Some(tree) = item.use_tree() else {
            return;
        };
        let vis = vis_of(node);
        let local = self.in_local_scope();
        let mut flat = Vec::new();
        flatten_use(&tree, &[], false, &mut flat);
        for (path, global, binding, leaf) in flat {
            let cfg = path_conditions(&self.conditions, node, &path);
            let reexport = matches!(vis, Vis::Public) && !local;
            let item_index = match (&binding, reexport) {
                (Binding::Name(name), true) => Some(self.add_item_at(
                    node,
                    leaf_name_offset(&leaf),
                    name.clone(),
                    ItemKind::Use,
                    vis.clone(),
                )),
                _ => None,
            };
            self.facts.uses.push(RawUse {
                inline: self.inline.clone(),
                vis: vis.clone(),
                path,
                global,
                binding,
                item: item_index,
                line: self.line_at(self.cursor),
                cfg,
                macro_use: false,
                scope: if local {
                    ImportScope::Block
                } else {
                    ImportScope::Module
                },
            });
        }
    }

    /// `extern crate name as alias;` binds the crate in the module, the same as
    /// an import.
    fn extern_crate(&mut self, node: &SyntaxNode) {
        let Some(item) = ast::ExternCrate::cast(node.clone()) else {
            return;
        };
        let Some(name) = item.name_ref() else {
            return;
        };
        let name = name.text().to_string();
        let (path, global) = if name == "self" {
            (vec!["crate".to_owned()], false)
        } else {
            (vec![name.clone()], true)
        };
        let binding = match item.rename() {
            Some(rename) if rename.underscore_token().is_some() => Binding::Underscore,
            Some(rename) => match rename.name() {
                Some(alias) => Binding::Name(plain_name(&alias)),
                None => return,
            },
            None => Binding::Name(name),
        };
        self.facts.uses.push(RawUse {
            inline: self.inline.clone(),
            vis: vis_of(node),
            path,
            global,
            binding,
            item: None,
            line: self.line_at(self.cursor),
            cfg: self.conditions.clone(),
            macro_use: item.attrs().any(|attr| loads_macros(&attr_body(&attr))),
            scope: if self.in_local_scope() {
                ImportScope::Block
            } else {
                ImportScope::Crate
            },
        });
    }

    fn add_ref(&mut self, kind: RefKind, origin: Origin) {
        let origin = match origin {
            Origin::Body if !self.in_body() => Origin::Signature,
            other => other,
        };
        self.facts.refs.push(RawRef {
            inline: self.inline.clone(),
            owner: self.owner(),
            kind,
            origin,
            test_only: self.test_only(),
            under_cfg: self.cfg_off(),
            line: self.line_at(self.cursor),
            cfg: self.conditions.clone(),
            output: false,
            invocation: false,
            included: false,
        });
    }

    fn path(&mut self, node: &SyntaxNode) {
        let Some(path) = ast::Path::cast(node.clone()) else {
            return;
        };
        let parent = node.parent().map(|parent| parent.kind());
        if matches!(
            parent,
            Some(SyntaxKind::PATH_META | SyntaxKind::TOKEN_TREE_META | SyntaxKind::KEY_VALUE_META)
        ) {
            self.attribute_path(&path);
            return;
        }
        if matches!(
            parent,
            Some(
                SyntaxKind::PATH
                    | SyntaxKind::USE_TREE
                    | SyntaxKind::VISIBILITY
                    | SyntaxKind::MACRO_CALL
            )
        ) {
            return;
        }
        let (segments, global) = self.segments_of(&path);
        if !segments.is_empty() {
            let cfg = path_conditions(&self.conditions, node, &segments);
            self.add_ref(RefKind::Path { segments, global }, Origin::Body);
            if let Some(added) = self.facts.refs.last_mut() {
                added.cfg = cfg;
            }
        }
    }

    /// A bare identifier in a pattern without `ref`, `mut` or `@` can name a
    /// constant, a unit struct or a unit variant in scope.
    fn ident_pat(&mut self, node: &SyntaxNode) {
        let Some(pat) = ast::IdentPat::cast(node.clone()) else {
            return;
        };
        if pat.ref_token().is_some() || pat.mut_token().is_some() || pat.at_token().is_some() {
            return;
        }
        // In `S { a }`, `a` is a shorthand field binding, never a constant.
        if node.parent().is_some_and(|parent| {
            ast::RecordPatField::cast(parent).is_some_and(|field| field.colon_token().is_none())
        }) {
            return;
        }
        let Some(name) = pat.name() else {
            return;
        };
        self.add_ref(
            RefKind::Path {
                segments: vec![plain_name(&name)],
                global: false,
            },
            Origin::Pattern,
        );
    }

    /// The path of an attribute, for example `#[tokio::main]`, is a reference
    /// when it has a crate prefix. A single name needs an import, which is a
    /// reference already, so a single name on an item is only an
    /// [`RefKind::Attribute`]. The attributes of the compiler and its tools
    /// are not references.
    fn attribute_path(&mut self, path: &ast::Path) {
        let (mut segments, global) = path_segments(path);
        if is_builtin_attribute(&segments.join("::")) {
            return;
        }
        if segments.len() > 1 {
            self.add_ref(RefKind::Path { segments, global }, Origin::Attr);
            self.mark_invocation();
        } else if !global
            && on_item(path)
            && let Some(name) = segments.pop()
        {
            self.add_ref(RefKind::Attribute(name), Origin::Attr);
            self.mark_invocation();
        }
    }

    /// The segments of a path. `Self` becomes the path of the self type of the
    /// enclosing `impl` block, when that type is a plain path.
    fn segments_of(&self, path: &ast::Path) -> (Vec<String>, bool) {
        let (mut segments, global) = path_segments(path);
        if segments.first().is_some_and(|first| first == "Self")
            && let Some(self_ty) = self.impl_self()
        {
            segments.splice(0..1, self_ty);
            segments.shrink_to_fit();
        }
        (segments, global)
    }

    fn method_call(&mut self, node: &SyntaxNode) {
        if let Some(name) = ast::MethodCallExpr::cast(node.clone()).and_then(|call| call.name_ref())
        {
            // A method chain spans lines: the place is the name, not the receiver.
            self.cursor = usize::from(name.syntax().text_range().start());
            self.add_ref(RefKind::Method(name.text().to_string()), Origin::Body);
        }
    }

    fn field_access(&mut self, node: &SyntaxNode) {
        if let Some(name) = ast::FieldExpr::cast(node.clone()).and_then(|access| access.name_ref())
        {
            self.cursor = usize::from(name.syntax().text_range().start());
            self.add_ref(RefKind::Field(name.text().to_string()), Origin::Body);
        }
    }

    fn record_field(&mut self, node: &SyntaxNode) {
        let (field, path) = if let Some(field) = ast::RecordExprField::cast(node.clone()) {
            let record = node.ancestors().find_map(ast::RecordExpr::cast);
            (
                field.field_name().map(|name| name.text().to_string()),
                record.and_then(|record| record.path()),
            )
        } else if let Some(field) = ast::RecordPatField::cast(node.clone()) {
            let record = node.ancestors().find_map(ast::RecordPat::cast);
            let name = field.field_name().map(|name| match name {
                ast::NameOrNameRef::Name(name) => name.text().to_string(),
                ast::NameOrNameRef::NameRef(name) => name.text().to_string(),
            });
            (name, record.and_then(|record| record.path()))
        } else {
            return;
        };
        let Some(field) = field else {
            return;
        };
        let (segments, global) = path.map_or_default(|path| self.segments_of(&path));
        if segments.is_empty() {
            self.add_ref(RefKind::Field(field), Origin::Body);
            return;
        }
        self.add_ref(
            RefKind::RecordField {
                segments,
                global,
                field,
            },
            Origin::Body,
        );
    }

    /// Struct update syntax, `S { a, ..base }`, reads each field of `S`, so
    /// each field must be visible here. The field name `..` stands for all
    /// fields.
    fn record_spread(&mut self, node: &SyntaxNode) {
        let Some(list) = ast::RecordExprFieldList::cast(node.clone()) else {
            return;
        };
        if list.dotdot_token().is_none() {
            return;
        }
        let Some(path) = node
            .parent()
            .and_then(ast::RecordExpr::cast)
            .and_then(|record| record.path())
        else {
            return;
        };
        let (segments, global) = self.segments_of(&path);
        if segments.is_empty() {
            return;
        }
        self.add_ref(
            RefKind::RecordField {
                segments,
                global,
                field: ALL_FIELDS.to_owned(),
            },
            Origin::Body,
        );
    }

    /// Marks the last reference as the path of an attribute or of a macro call
    /// in the place of an item.
    fn mark_invocation(&mut self) {
        if let Some(reference) = self.facts.refs.last_mut() {
            reference.invocation = true;
        }
    }

    /// Adds the references of the path of a macro call. Returns true when the
    /// macro writes its input into its output, see [`OUTPUT_MACROS`].
    fn macro_name_refs(&mut self, node: &SyntaxNode, call: &ast::MacroCall) -> bool {
        let Some(path) = call.path() else {
            return false;
        };
        let Some(name) = path.segment().and_then(|segment| segment.name_ref()) else {
            return false;
        };
        let item_position = is_item_position(node);
        let (segments, global) = path_segments(&path);
        let single = segments.len() == 1 && !global;
        if segments.len() > 1 {
            self.add_ref(RefKind::Path { segments, global }, Origin::Macro);
            if item_position {
                self.mark_invocation();
            }
        }
        self.add_ref(RefKind::Macro(name.text().to_string()), Origin::Macro);
        if calls_write_fmt(name.text()) {
            self.add_ref(RefKind::Method(WRITE_METHOD.to_owned()), Origin::Macro);
        }
        if single && item_position {
            self.mark_invocation();
        }
        if name.text() == "include"
            && let Some(file) = call.token_tree().as_ref().and_then(single_string)
            && let Some(site) = self.facts.refs.pop()
        {
            self.facts
                .code_includes
                .push(CodeInclude { path: file, site });
        }
        OUTPUT_MACROS.contains(&name.text())
    }

    fn macro_call(&mut self, node: &SyntaxNode) {
        let Some(call) = ast::MacroCall::cast(node.clone()) else {
            return;
        };
        if is_item_position(node) && !self.in_local_scope() && self.owner().is_none() {
            self.call_modules(&call);
            self.call_uses(&call);
        }
        let quoted = self.macro_name_refs(node, &call);
        if let Some(tree) = call.token_tree() {
            let origin = if writes_pub(tree.syntax()) {
                Origin::PublicMacro
            } else {
                Origin::Macro
            };
            self.token_refs(tree.syntax(), origin, quoted);
        }
    }

    /// Adds the modules that a macro call in the place of an item declares.
    fn call_modules(&mut self, call: &ast::MacroCall) {
        let inline = self.inline.clone();
        for folder in folders(call, &inline) {
            let source = format!("{} mod files;", automod_visibility(call));
            let at = call
                .path()
                .map_or_else(|| call.syntax().clone(), |path| path.syntax().clone());
            let items = self.macro_items(&source, &[at.text_range().start()], &[]);
            let folder = ModuleDecl {
                under_cfg: self.under_cfg() || folder.under_cfg,
                cfg_off: self.cfg_off() || folder.cfg_off,
                test_only: self.test_only() || folder.test_only,
                ..folder
            };
            let entries = items.into_iter().map(|item| (item, folder.clone()));
            self.facts.module_folders.extend(entries);
        }
        if let Some(modules) = token_modules(call) {
            // The macro can add a `cfg` that the syntax does not show.
            let items =
                self.macro_items(&modules.source, &modules.names, &[UNKNOWN_CFG.to_owned()]);
            self.facts.items.extend(items);
            let mut decls = token_declarations(call, &inline, self.edition);
            for decl in &mut decls {
                decl.test_only |= self.test_only();
            }
            self.facts.modules.extend(decls);
        }
    }

    /// Adds the imports in the tokens of a macro call in the place of an item.
    /// Such an import is no item, because the macro can need its keyword.
    fn call_uses(&mut self, call: &ast::MacroCall) {
        let Some(source) = token_uses(call) else {
            return;
        };
        let facts = extract(&source, self.edition).unwrap_or_default();
        // The macro can add a `cfg` that the syntax does not show.
        let conditions = self.conditions.extended(&[UNKNOWN_CFG.to_owned()]);
        let uses: Vec<RawUse> = facts
            .uses
            .into_iter()
            .map(|import| RawUse {
                inline: self.inline.joined(&import.inline),
                item: None,
                line: self.line_at(self.cursor),
                cfg: conditions.joined(&import.cfg),
                scope: ImportScope::Macro,
                ..import
            })
            .collect();
        self.facts.uses.extend(uses);
    }

    /// The items of the modules in `source`, in the context of the macro call
    /// that the walk is in. `names` holds the offset of the name of each module
    /// in this file, and `cfg` the conditions that the macro can add.
    fn macro_items(&self, source: &str, names: &[TextSize], cfg: &[String]) -> Vec<RawItem> {
        let Ok(facts) = extract(source, self.edition) else {
            return Vec::new();
        };
        let conditions = self.conditions.extended(cfg);
        let items = facts.items.into_iter().zip(names).map(|(item, &name)| {
            let (line, column) = self.line_col(usize::from(name));
            RawItem {
                inline: self.inline.joined(&item.inline),
                line,
                column,
                end_line: line,
                end_column: column.saturating_add(1),
                vis_span: None,
                test_only: self.test_only() || item.test_only,
                under_cfg: !cfg.is_empty() || self.under_cfg() || item.under_cfg,
                cfg: conditions.joined(&item.cfg),
                flags: ItemFlags {
                    in_macro: true,
                    ..item.flags
                },
                ..item
            }
        });
        items.collect()
    }

    fn macro_def(&mut self, node: &SyntaxNode) {
        let name = ast::AnyHasName::cast(node.clone()).and_then(|named| named.name());
        let Some(name) = name else {
            return;
        };
        let index = self.add_item(node, plain_name(&name), ItemKind::Macro, vis_of(node));
        self.push(node, Frame::Owner(index));
        let tree = node
            .children()
            .filter(|child| child.kind() == SyntaxKind::TOKEN_TREE)
            .collect::<Vec<_>>();
        for tree in tree {
            self.facts.defined.read(&tree, self.edition);
            let origin = if writes_pub(&tree) {
                Origin::PublicMacro
            } else {
                Origin::Macro
            };
            self.token_refs(&tree, origin, false);
        }
    }

    /// The references of the names in a token tree. With `quoted` true, the
    /// tree is the tokens of an output macro such as `quote!`.
    fn token_refs(&mut self, tree: &SyntaxNode, origin: Origin, quoted: bool) {
        let mut paths = paths_in_tree(tree);
        if origin == Origin::Attr {
            paths.extend(paths_in_attribute_strings(tree, self.edition));
        }
        for mut path in paths {
            if let (Some(first), Some(self_ty)) = (path.segments.first(), self.impl_self())
                && first == "Self"
            {
                let mut segments = self_ty;
                segments.extend(path.segments.into_iter().skip(1));
                path.segments = segments;
            }
            let Some((output, method)) = output_path(&mut path, quoted) else {
                continue;
            };
            for kind in token_ref_kinds(path, output).into_iter().chain(method) {
                self.add_ref(kind, origin);
                if let Some(reference) = self.facts.refs.last_mut() {
                    reference.output = output;
                }
            }
        }
    }

    fn attr_refs(&mut self, owner: &ast::AnyHasAttrs) {
        let start = self.cursor;
        for attr in owner.attrs() {
            self.cursor = usize::from(attr.syntax().text_range().start());
            if let Some(meta) = attr.meta() {
                self.meta_refs(meta);
            }
        }
        self.cursor = start;
    }

    /// The references of one attribute. The attributes inside `cfg_attr(..)`
    /// and `unsafe(..)` count, because one `cfg` branch can apply them.
    fn meta_refs(&mut self, meta: ast::Meta) {
        match meta {
            ast::Meta::TokenTreeMeta(meta) => {
                if let Some(tree) = meta.token_tree() {
                    self.token_refs(tree.syntax(), Origin::Attr, false);
                }
            }
            ast::Meta::KeyValueMeta(meta) => self.key_value(&meta),
            ast::Meta::CfgAttrMeta(meta) => {
                for inner in meta.metas() {
                    self.meta_refs(inner);
                }
            }
            ast::Meta::UnsafeMeta(meta) => {
                if let Some(inner) = meta.meta() {
                    self.meta_refs(inner);
                }
            }
            ast::Meta::CfgMeta(_) | ast::Meta::PathMeta(_) => {}
        }
    }

    fn key_value(&mut self, meta: &ast::KeyValueMeta) {
        let is_doc = meta
            .path()
            .is_some_and(|path| path.syntax().text() == "doc");
        let Some(expr) = meta.expr() else {
            return;
        };
        if is_doc && let ast::Expr::MacroExpr(call) = &expr {
            self.facts.doc_includes.extend(doc_include(call));
            return;
        }
        self.token_refs(expr.syntax(), Origin::Attr, false);
    }

    /// The code blocks of the doc comments of the file. Each run of doc
    /// comments with only whitespace between them is one Markdown text.
    fn docs(&mut self, root: &SyntaxNode) {
        let mut blocks: Vec<(String, u32)> = Vec::new();
        let mut last_end: Option<usize> = None;
        for token in root
            .descendants_with_tokens()
            .filter_map(ra_ap_syntax::NodeOrToken::into_token)
        {
            let Some(comment) = ast::AnyComment::cast(token.clone()) else {
                continue;
            };
            if comment.doc_kind().is_none() {
                continue;
            }
            let start = usize::from(token.text_range().start());
            let joined = last_end.is_some_and(|end| {
                self.text
                    .get(end..start)
                    .is_some_and(|gap| gap.trim().is_empty())
            });
            if !joined || blocks.is_empty() {
                blocks.push((String::new(), self.line_at(start)));
            }
            if let Some((block, _)) = blocks.last_mut() {
                block.push_str(comment.text());
                block.push('\n');
            }
            last_end = Some(usize::from(token.text_range().end()));
        }
        for (block, line) in &blocks {
            let refs = doc_refs_at(block, self.edition, *line);
            self.facts.refs.extend(refs);
        }
    }
}

/// The condition of an unknown `cfg`, for example a `cfg` in a `cfg_attr`.
pub const UNKNOWN_CFG: &str = "?";

/// The conditions of the `cfg` attributes of a node, outer and inner, with no
/// whitespace: `test` for `#[cfg(test)]`. `#[test]`, also with a path such as
/// `#[tokio::test]`, and the built-in `#[bench]` give `test`, because only a
/// test build compiles them. Another test attribute, for example
/// `#[test_case(1)]`, a `cfg_attr` that can add a `cfg` or a test attribute, and
/// a module with more than one candidate file give [`UNKNOWN_CFG`].
pub fn cfg_conditions(owner: &ast::AnyHasAttrs) -> Vec<String> {
    owner
        .attrs()
        .filter_map(|attr| {
            let body = attr_body(&attr);
            if let Some(condition) = body.strip_prefix("cfg(") {
                return Some(condition.strip_suffix(')').unwrap_or(condition).to_owned());
            }
            let name = body.split('(').next().unwrap_or(&body);
            if name.rsplit("::").next() == Some("test") || crate::attrs::is_bench_attribute(name) {
                return Some("test".to_owned());
            }
            if crate::attrs::is_test_attribute(&body) {
                return Some(UNKNOWN_CFG.to_owned());
            }
            body.strip_prefix("cfg_attr(")
                .filter(|rest| {
                    rest.contains("cfg(")
                        || crate::attrs::split_list(rest.strip_suffix(')').unwrap_or(rest))
                            .iter()
                            .skip(1)
                            .any(|attr| crate::attrs::is_test_attribute(attr))
                })
                .map(|_| UNKNOWN_CFG.to_owned())
        })
        .chain(crate::attrs::selects_file(owner.syntax()).then(|| UNKNOWN_CFG.to_owned()))
        .collect()
}

/// True when a `cfg` attribute of the node can be off in a build with all
/// features and tests.
fn cfg_can_be_off(owner: &ast::AnyHasAttrs) -> bool {
    owner.attrs().any(|attr| {
        let body = attr_body(&attr);
        body.strip_prefix("cfg(")
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(|condition| crate::attrs::cfg_value_all_features(condition) != Some(true))
    })
}

/// The field name of a [`RefKind::RecordField`] that stands for each field of
/// the struct: struct update syntax reads them all.
pub const ALL_FIELDS: &str = "..";

/// True when an inner attribute that is a direct child of `node` allows the
/// `dead_code` lint: `#![allow(dead_code)]` at the top of a file or a module.
fn inner_allows_dead(node: &SyntaxNode) -> bool {
    node.children()
        .filter_map(ast::Attr::cast)
        .filter(|attr| attr.excl_token().is_some())
        .flat_map(|attr| applied_bodies(&attr))
        .any(|body| allows_dead(&body))
}

/// True when the body of an attribute on `extern crate` can be `macro_use`.
/// A `cfg_attr` counts, because its condition can hold.
fn loads_macros(body: &str) -> bool {
    body == "macro_use"
        || body.starts_with("macro_use(")
        || (body.starts_with("cfg_attr(") && body.contains("macro_use"))
}

/// The value of a token tree with one string literal and an optional trailing
/// comma, for example `("inc.rs")`, `("inc.rs",)` or `{"inc.rs"}`.
fn single_string(tree: &ast::TokenTree) -> Option<String> {
    let mut tokens = tree
        .syntax()
        .children_with_tokens()
        .filter_map(ra_ap_syntax::NodeOrToken::into_token)
        .filter(|token| {
            !token.kind().is_trivia()
                && !matches!(
                    token.kind(),
                    SyntaxKind::L_PAREN
                        | SyntaxKind::R_PAREN
                        | SyntaxKind::L_CURLY
                        | SyntaxKind::R_CURLY
                        | SyntaxKind::L_BRACK
                        | SyntaxKind::R_BRACK
                )
        });
    let token = tokens.next()?;
    let trailing = tokens.next();
    let valid_end = trailing.is_none()
        || (trailing.is_some_and(|tok| tok.kind() == SyntaxKind::COMMA) && tokens.next().is_none());
    if !valid_end || tree.syntax().children().next().is_some() {
        return None;
    }
    let literal = ast::String::cast(token)?;
    let value = literal.value().ok()?.into_owned();
    Some(value)
}

fn string_literals(node: &SyntaxNode) -> Vec<String> {
    node.descendants_with_tokens()
        .filter_map(ra_ap_syntax::NodeOrToken::into_token)
        .filter(|token| token.kind() == SyntaxKind::STRING)
        .filter_map(|token| {
            let text = token.text();
            Some(text.strip_prefix('"')?.strip_suffix('"')?.to_owned())
        })
        .collect()
}

/// The documentation text of one item, with the file line of each text line,
/// and the files that `#[doc = include_str!(..)]` reads.
#[derive(Default)]
struct DocText {
    text: String,
    lines: Vec<u32>,
    /// The path and the line of each file.
    includes: Vec<(DocPath, u32)>,
}

impl DocText {
    fn push(&mut self, text: &str, first: u32) {
        let count = u32::try_from(text.lines().count().max(1)).unwrap_or(u32::MAX);
        self.lines
            .extend((0..count).map(|offset| first.saturating_add(offset)));
        self.text.push_str(text);
        self.text.push('\n');
    }
}

/// Adds the text of a `doc = ".."` attribute, also inside `cfg_attr(..)`, and
/// the file of a `doc = include_str!(..)` attribute.
fn doc_meta(meta: ast::Meta, line: u32, docs: &mut DocText) {
    match meta {
        ast::Meta::KeyValueMeta(meta) => {
            let is_doc = meta
                .path()
                .is_some_and(|path| path.syntax().text() == "doc");
            let Some(expr) = meta.expr().filter(|_| is_doc) else {
                return;
            };
            if let ast::Expr::MacroExpr(call) = &expr {
                docs.includes
                    .extend(doc_include(call).map(|path| (path, line)));
                return;
            }
            for text in string_literals(expr.syntax()) {
                docs.push(&text.replace("\\n", "\n"), line);
            }
        }
        ast::Meta::CfgAttrMeta(meta) => {
            for inner in meta.metas() {
                doc_meta(inner, line, docs);
            }
        }
        ast::Meta::UnsafeMeta(_)
        | ast::Meta::TokenTreeMeta(_)
        | ast::Meta::CfgMeta(_)
        | ast::Meta::PathMeta(_) => {}
    }
}

/// The file of a `doc = include_str!(..)` attribute. The literals of a
/// `concat!` form one path, and `env!("CARGO_MANIFEST_DIR")` makes the path
/// relative to the folder of the package.
fn doc_include(call: &ast::MacroExpr) -> Option<DocPath> {
    let call = call.macro_call()?;
    let name = call.path()?.segment()?.name_ref()?;
    if name.text() != "include_str" {
        return None;
    }
    let tree = call.token_tree()?;
    // A comment can have the name of the variable, so only an `env` token and
    // a literal count.
    let calls_env = tree
        .syntax()
        .descendants_with_tokens()
        .any(|part| part.kind() == SyntaxKind::IDENT && part.to_string() == "env");
    let literals = string_literals(tree.syntax());
    let from_package = calls_env && literals.iter().any(|part| part == "CARGO_MANIFEST_DIR");
    let path: String = literals
        .into_iter()
        .filter(|part| !(from_package && part == "CARGO_MANIFEST_DIR"))
        .collect();
    (!path.is_empty()).then_some(DocPath { path, from_package })
}

/// True when macro tokens can write a `pub` item: they hold the `pub`
/// keyword or a `$name:vis` fragment.
fn writes_pub(tree: &SyntaxNode) -> bool {
    let mut after_colon = false;
    for token in tree
        .descendants_with_tokens()
        .filter_map(ra_ap_syntax::NodeOrToken::into_token)
    {
        match token.kind() {
            SyntaxKind::PUB_KW => return true,
            SyntaxKind::COLON => after_colon = true,
            SyntaxKind::IDENT if after_colon && token.text() == "vis" => return true,
            SyntaxKind::WHITESPACE | SyntaxKind::COMMENT => {}
            _ => after_colon = false,
        }
    }
    false
}

pub fn vis_of(node: &SyntaxNode) -> Vis {
    let Some(vis) = ast::AnyHasVisibility::cast(node.clone()).and_then(|owner| owner.visibility())
    else {
        return Vis::Private;
    };
    match vis.kind() {
        VisibilityKind::Pub => Vis::Public,
        VisibilityKind::PubCrate => Vis::Crate,
        VisibilityKind::PubSuper => Vis::Super,
        VisibilityKind::PubSelf => Vis::In(vec!["self".to_owned()]),
        VisibilityKind::In(path) => Vis::In(path_segments(&path).0),
    }
}

/// The segments of a path, as text, and whether it starts with `::`. A
/// qualified segment such as `<T as Trait>` ends the path before it.
pub fn path_segments(path: &ast::Path) -> (Vec<String>, bool) {
    // Most paths have one segment. The graph keeps the list, so it has no
    // spare capacity.
    let mut segments = Vec::with_capacity(1);
    let global = path
        .first_segment()
        .is_some_and(|segment| segment.coloncolon_token().is_some());
    for segment in path.segments() {
        let text = match segment.kind() {
            Some(ast::PathSegmentKind::Name(name)) => name.text().to_string(),
            Some(ast::PathSegmentKind::SelfTypeKw) => "Self".to_owned(),
            Some(ast::PathSegmentKind::SelfKw) => "self".to_owned(),
            Some(ast::PathSegmentKind::SuperKw) => "super".to_owned(),
            Some(ast::PathSegmentKind::CrateKw) => "crate".to_owned(),
            Some(ast::PathSegmentKind::Type { .. }) | None => {
                segments.clear();
                continue;
            }
        };
        segments.push(
            text.strip_prefix("r#")
                .map_or_else(|| text.clone(), str::to_owned),
        );
    }
    segments.shrink_to_fit();
    (segments, global)
}

/// The path of a type, when the type is a plain path: `a::B<T>` gives `a::B`.
fn type_path(ty: &ast::Type) -> Option<Vec<String>> {
    match ty {
        ast::Type::PathType(path) => {
            let (segments, _) = path_segments(&path.path()?);
            (!segments.is_empty()).then_some(segments)
        }
        _ => None,
    }
}
