//! The references of the graph, and the view that other modules read them with.
//!
//! [`RefView`] hides how the graph stores the names of a reference. A module
//! outside the graph reads the names only through its methods.

use std::ops::Deref;

use super::extract::{Origin, RefKind};
use super::shared_list::SharedList;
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
    pub(super) kind: RefKind,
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
    pub(super) segments: &'g [String],
    pub(super) global: bool,
}

impl<'g> RefPath<'g> {
    /// The first segment.
    pub fn first(self) -> Option<&'g str> {
        self.segments.first().map(String::as_str)
    }

    /// The last segment.
    pub fn last(self) -> Option<&'g str> {
        self.segments.last().map(String::as_str)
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
        match self.data.kind {
            RefKind::Path { .. } => RefForm::Path,
            RefKind::Method(_) => RefForm::Method,
            RefKind::Field(_) => RefForm::Field,
            RefKind::RecordField { .. } => RefForm::RecordField,
            RefKind::Macro(_) => RefForm::Macro,
            RefKind::Member(_) => RefForm::Member,
            RefKind::Attribute(_) => RefForm::Attribute,
        }
    }

    /// The path of a path in code, or `None` for each other form.
    pub fn path(self) -> Option<RefPath<'g>> {
        match &self.data.kind {
            RefKind::Path { segments, global } => Some(RefPath {
                segments,
                global: *global,
            }),
            _ => None,
        }
    }

    /// The path that the code writes: a path in code, or the path of the struct
    /// or the variant around a record field.
    pub fn written_path(self) -> Option<RefPath<'g>> {
        match &self.data.kind {
            RefKind::Path { segments, global }
            | RefKind::RecordField {
                segments, global, ..
            } => Some(RefPath {
                segments,
                global: *global,
            }),
            _ => None,
        }
    }

    /// The name of a method call, a field access or a member name in tokens.
    /// The type that holds the member is unknown.
    pub fn member_name(self) -> Option<&'g str> {
        match &self.data.kind {
            RefKind::Method(name) | RefKind::Field(name) | RefKind::Member(name) => Some(name),
            _ => None,
        }
    }

    /// The name of a macro call `name!`.
    pub fn macro_name(self) -> Option<&'g str> {
        match &self.data.kind {
            RefKind::Macro(name) => Some(name),
            _ => None,
        }
    }

    /// The name of a one-name attribute, see [`RefKind::Attribute`].
    pub fn attribute_name(self) -> Option<&'g str> {
        match &self.data.kind {
            RefKind::Attribute(name) => Some(name),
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
        self.refs.iter().map(|data| RefView { data })
    }

    /// The reference at `index`.
    pub fn reference(&self, index: usize) -> RefView<'_> {
        RefView {
            data: &self.refs[index],
        }
    }

    /// A graph with one reference: a path with one segment.
    #[cfg(test)]
    pub fn with_path_ref(name: &str, origin: Origin) -> Self {
        Self {
            refs: vec![Ref {
                krate: 0,
                module: 0,
                owner: None,
                kind: RefKind::Path {
                    segments: vec![name.to_owned()],
                    global: false,
                },
                origin,
                test_only: false,
                under_cfg: false,
                file: 0,
                line: 1,
                cfg: SharedList::default(),
                output: false,
                invocation: false,
                included: false,
            }],
            ..Self::default()
        }
    }
}
