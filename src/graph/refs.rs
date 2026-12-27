//! The references of the graph, and the view that other modules read them with.
//!
//! [`RefView`] hides how the graph stores the names of a reference. A module
//! outside the graph reads the names only through its methods.

use std::ops::Deref;

use super::extract::{Origin, RefKind};
use super::shared_list::SharedList;
use super::symbols::{Segments, Symbol, Symbols};
use super::{CrateId, FileId, Graph, ItemId, ModuleId};

/// One reference.
#[derive(Debug, Clone)]
pub struct Ref {
    /// The crate of the code.
    pub krate: CrateId,
    /// The module of the code.
    pub module: ModuleId,
    /// The item that holds the code.
    pub owner: Option<ItemId>,
    /// The way that the code names something. Read it through [`RefView`].
    pub(super) names: RefNames,
    /// Where the reference is.
    pub origin: Origin,
    /// True in test code.
    pub test_only: bool,
    /// True when a `cfg` that can be off in a build with all features and
    /// tests is on the code or on a module declaration of its file.
    pub under_cfg: bool,
    /// The file of the code. For the code of an included or macro-declared
    /// file, the file of the call.
    pub file: FileId,
    /// The one-based line of the code, or zero when the place is not known.
    pub line: u32,
    /// See [`RefView::cfg`].
    pub(super) cfg: SharedList,
    /// True for a name in the tokens of an output macro such as `quote!`,
    /// but not for a `#name` variable.
    pub output: bool,
    /// True for the path of an attribute, for example `#[krate::name]`, and
    /// of a macro call in the place of an item, for example `krate::name!(..);`
    /// in a module.
    pub invocation: bool,
    /// True for the code of a file that the graph reads only for its
    /// references: an `include!` file or a module file that a macro or a block
    /// declares. The graph does not have the imports of these files.
    pub included: bool,
}

/// The names of a reference: a [`RefKind`] with its names in the [`Symbols`]
/// of the graph.
#[derive(Debug, Clone, Copy)]
pub(super) enum RefNames {
    /// See [`RefKind::Path`].
    Path { segments: Segments, global: bool },
    /// See [`RefKind::Method`].
    Method(Symbol),
    /// See [`RefKind::Field`].
    Field(Symbol),
    /// See [`RefKind::RecordField`].
    RecordField {
        segments: Segments,
        global: bool,
        field: Symbol,
    },
    /// See [`RefKind::Macro`].
    Macro(Symbol),
    /// See [`RefKind::Member`].
    Member(Symbol),
    /// See [`RefKind::Attribute`].
    Attribute(Symbol),
}

impl RefNames {
    /// Adds the names of `kind` to `symbols`, without the `r#` prefix of a raw
    /// identifier.
    pub(super) fn new(symbols: &mut Symbols, kind: &RefKind) -> Self {
        let mut path =
            |segments: &[String]| symbols.add_path(&mut segments.iter().map(|name| plain(name)));
        match kind {
            RefKind::Path { segments, global } => Self::Path {
                segments: path(segments),
                global: *global,
            },
            RefKind::RecordField {
                segments,
                global,
                field,
            } => Self::RecordField {
                segments: path(segments),
                global: *global,
                field: symbols.add(plain(field)),
            },
            RefKind::Method(name) => Self::Method(symbols.add(plain(name))),
            RefKind::Field(name) => Self::Field(symbols.add(plain(name))),
            RefKind::Macro(name) => Self::Macro(symbols.add(plain(name))),
            RefKind::Member(name) => Self::Member(symbols.add(plain(name))),
            RefKind::Attribute(name) => Self::Attribute(symbols.add(plain(name))),
        }
    }
}

/// The name without the `r#` prefix of a raw identifier. The items have their
/// names in this form.
pub(super) fn plain(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

/// The form of a reference, without its names. See [`RefKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefForm {
    /// See [`RefKind::Path`].
    Path,
    /// See [`RefKind::Method`].
    Method,
    /// See [`RefKind::Field`].
    Field,
    /// See [`RefKind::RecordField`].
    RecordField,
    /// See [`RefKind::Macro`].
    Macro,
    /// See [`RefKind::Member`].
    Member,
    /// See [`RefKind::Attribute`].
    Attribute,
}

/// The path of a reference.
#[derive(Debug, Clone, Copy)]
pub struct RefPath<'g> {
    symbols: &'g Symbols,
    segments: Segments,
    global: bool,
}

impl<'g> RefPath<'g> {
    /// The first segment.
    pub fn first(self) -> Option<&'g str> {
        self.names().next()
    }

    /// The last segment.
    pub fn last(self) -> Option<&'g str> {
        let last = self.symbols.path(self.segments).last()?;
        Some(self.symbols.name(*last))
    }

    /// The segments.
    pub(super) fn names(self) -> impl Iterator<Item = &'g str> {
        self.symbols.names(self.segments)
    }

    /// True when the graph knows that the path starts with `::`. For a record
    /// field in macro tokens, the graph can miss the `::` of the struct path.
    pub const fn is_global(self) -> bool {
        self.global
    }
}

/// One reference of a graph. The fields of [`Ref`] give its place, and the
/// methods give its names.
#[derive(Debug, Clone, Copy)]
pub struct RefView<'g> {
    data: &'g Ref,
    symbols: &'g Symbols,
}

impl Deref for RefView<'_> {
    type Target = Ref;

    fn deref(&self) -> &Ref {
        self.data
    }
}

impl<'g> RefView<'g> {
    /// The form of the reference.
    pub const fn form(self) -> RefForm {
        match self.data.names {
            RefNames::Path { .. } => RefForm::Path,
            RefNames::Method(_) => RefForm::Method,
            RefNames::Field(_) => RefForm::Field,
            RefNames::RecordField { .. } => RefForm::RecordField,
            RefNames::Macro(_) => RefForm::Macro,
            RefNames::Member(_) => RefForm::Member,
            RefNames::Attribute(_) => RefForm::Attribute,
        }
    }

    const fn path_of(self, segments: Segments, global: bool) -> RefPath<'g> {
        RefPath {
            symbols: self.symbols,
            segments,
            global,
        }
    }

    /// The path of a path in code, or `None` for each other form.
    pub const fn path(self) -> Option<RefPath<'g>> {
        match self.data.names {
            RefNames::Path { segments, global } => Some(self.path_of(segments, global)),
            _ => None,
        }
    }

    /// The path that the code writes: a path in code, or the path of the struct
    /// or the variant around a record field.
    pub const fn written_path(self) -> Option<RefPath<'g>> {
        match self.data.names {
            RefNames::Path { segments, global }
            | RefNames::RecordField {
                segments, global, ..
            } => Some(self.path_of(segments, global)),
            _ => None,
        }
    }

    /// The name of a method call, a field access or a member name in tokens.
    /// The type that holds the member is unknown.
    pub fn member_name(self) -> Option<&'g str> {
        match self.data.names {
            RefNames::Method(name) | RefNames::Field(name) | RefNames::Member(name) => {
                Some(self.symbols.name(name))
            }
            _ => None,
        }
    }

    /// The name of a macro call `name!`.
    pub fn macro_name(self) -> Option<&'g str> {
        match self.data.names {
            RefNames::Macro(name) => Some(self.symbols.name(name)),
            _ => None,
        }
    }

    /// The name of a one-name attribute, see [`RefKind::Attribute`].
    pub fn attribute_name(self) -> Option<&'g str> {
        match self.data.names {
            RefNames::Attribute(name) => Some(self.symbols.name(name)),
            _ => None,
        }
    }

    /// The `cfg` conditions on each enclosing node of the code in its file.
    pub fn cfg(self) -> &'g [String] {
        &self.data.cfg
    }
}

impl Graph {
    /// The references, in the order of their indexes.
    pub fn refs(&self) -> impl ExactSizeIterator<Item = RefView<'_>> {
        self.refs.iter().map(|data| RefView {
            data,
            symbols: &self.symbols,
        })
    }

    /// The reference at `index`.
    pub fn reference(&self, index: usize) -> RefView<'_> {
        RefView {
            data: &self.refs[index],
            symbols: &self.symbols,
        }
    }

    /// A graph with one reference: a path with one segment.
    #[cfg(test)]
    pub fn with_path_ref(name: &str, origin: Origin) -> Self {
        let mut graph = Self::default();
        let kind = RefKind::Path {
            segments: vec![name.to_owned()],
            global: false,
        };
        graph.refs.push(Ref {
            krate: 0,
            module: 0,
            owner: None,
            names: RefNames::new(&mut graph.symbols, &kind),
            origin,
            test_only: false,
            under_cfg: false,
            file: 0,
            line: 1,
            cfg: SharedList::default(),
            output: false,
            invocation: false,
            included: false,
        });
        graph
    }
}
