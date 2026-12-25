//! The facts that one attribute gives about its item.

use crate::graph::extract::ItemFlags;

/// The derives of the standard library. None of them declares a helper
/// attribute, except `#[default]`, which is a built-in attribute here.
const STD_DERIVES: [&str; 9] = [
    "Debug",
    "Clone",
    "Copy",
    "PartialEq",
    "Eq",
    "PartialOrd",
    "Ord",
    "Hash",
    "Default",
];

/// FFI export attributes that are always attribute macros and never derive
/// helpers, also when written as one name next to a non-standard derive.
const FFI_EXPORT_ATTRS: [&str; 3] = ["napi", "wasm_bindgen", "pyclass"];

/// True when the body of a `derive` attribute names a derive outside the
/// standard library.
fn derive_has_helpers(body: &str) -> bool {
    let Some(list) = body
        .split_once('(')
        .and_then(|(_, rest)| rest.strip_suffix(')'))
    else {
        return true;
    };
    list.split(',')
        .map(|name| name.rsplit("::").next().unwrap_or(name))
        .filter(|name| !name.is_empty())
        .any(|name| !STD_DERIVES.contains(&name))
}

/// The attributes of an item that are no attributes of the compiler.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnknownAttrs {
    /// An attribute with a path, for example `#[krate::name]`. A derive helper
    /// has one name, so this is an attribute macro.
    pub path: bool,
    /// A known FFI export attribute macro, for example `#[napi]`. It is never
    /// a derive helper.
    pub known_macro: bool,
    /// An attribute with one name.
    pub plain: bool,
    /// An attribute with one name inside `cfg_attr`.
    pub conditional: bool,
}

impl UnknownAttrs {
    /// True when one of the attributes is an attribute macro and no derive
    /// helper. `helpers` is true for an item that can have a derive helper, and
    /// `parent` has the flags of the item around it.
    ///
    /// A derive of the standard library declares no helper, so an unknown
    /// attribute next to it is an attribute macro, for example
    /// `#[napi(object)]` with `#[derive(Default)]`. A plain attribute is also
    /// there in a build without the derive of a `cfg_attr`, so only a plain
    /// derive can explain it.
    pub const fn has_macro(self, helpers: bool, own: &ItemFlags, parent: &ItemFlags) -> bool {
        let plain = helpers && (own.helper_derive || parent.helper_derive);
        let conditional = plain || (helpers && (own.cfg_helper_derive || parent.cfg_helper_derive));
        self.path
            || self.known_macro
            || (self.plain && !plain)
            || (self.conditional && !conditional)
    }
}

/// Adds the facts of one attribute body. `conditional` is true inside
/// `cfg_attr`.
pub fn read_attribute(
    body: &str,
    conditional: bool,
    flags: &mut ItemFlags,
    unknown: &mut UnknownAttrs,
) {
    let name = body.split(['(', '=']).next().unwrap_or(body);
    let last = name.rsplit("::").next().unwrap_or(name);
    flags.external |= matches!(last, "no_mangle" | "export_name" | "used")
        || body.starts_with("unsafe(no_mangle")
        || body.starts_with("unsafe(export_name");
    flags.allow_dead |= allows_dead(body);
    flags.macro_export |= last == "macro_export";
    flags.derive |= last == "derive";
    let helpers = last == "derive" && derive_has_helpers(body);
    flags.helper_derive |= helpers && !conditional;
    flags.cfg_helper_derive |= helpers && conditional;
    flags.proc_macro |= matches!(
        last,
        "proc_macro" | "proc_macro_derive" | "proc_macro_attribute"
    );
    if !is_builtin_attribute(name) {
        let kind = if name.contains("::") {
            &mut unknown.path
        } else if FFI_EXPORT_ATTRS.contains(&name) {
            &mut unknown.known_macro
        } else if conditional {
            &mut unknown.conditional
        } else {
            &mut unknown.plain
        };
        *kind = true;
    }
}

/// True when the attribute body allows or expects the `dead_code` lint.
pub fn allows_dead(body: &str) -> bool {
    let name = body.split(['(', '=']).next().unwrap_or(body);
    let last = name.rsplit("::").next().unwrap_or(name);
    (last == "allow" || last == "expect") && (body.contains("dead_code") || body.contains("unused"))
}

/// True for an attribute that the compiler or a tool defines, not a macro.
pub fn is_builtin_attribute(path: &str) -> bool {
    const BUILTIN: [&str; 45] = [
        "cfg",
        "default",
        "cfg_attr",
        "derive",
        "doc",
        "allow",
        "warn",
        "deny",
        "forbid",
        "expect",
        "inline",
        "cold",
        "must_use",
        "deprecated",
        "path",
        "test",
        "bench",
        "ignore",
        "should_panic",
        "repr",
        "non_exhaustive",
        "macro_export",
        "macro_use",
        "automatically_derived",
        "track_caller",
        "no_mangle",
        "export_name",
        "link_section",
        "link",
        "link_name",
        "used",
        "unsafe",
        "target_feature",
        "proc_macro",
        "proc_macro_derive",
        "proc_macro_attribute",
        "global_allocator",
        "panic_handler",
        "diagnostic",
        "no_implicit_prelude",
        "naked",
        "collapse_debuginfo",
        "instruction_set",
        "debugger_visualizer",
        "no_link",
    ];
    let first = path.split("::").next().unwrap_or(path);
    BUILTIN.contains(&first) || matches!(first, "rustfmt" | "clippy" | "rustdoc")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_macro_with(attrs: &[(&str, bool)]) -> bool {
        let mut flags = ItemFlags::default();
        let mut unknown = UnknownAttrs::default();
        for &(body, conditional) in attrs {
            read_attribute(body, conditional, &mut flags, &mut unknown);
        }
        unknown.has_macro(true, &flags, &ItemFlags::default())
    }

    #[test]
    fn ffi_export_attrs_are_macros_even_with_non_std_derive() {
        for attr in [
            "napi",
            "napi(object)",
            "napi(string_enum=\"lowercase\")",
            "wasm_bindgen",
            "wasm_bindgen(getter)",
            "pyclass",
            "pyclass(get_all)",
        ] {
            assert!(
                has_macro_with(&[(attr, false), ("derive(serde::Deserialize)", false)]),
                "{attr} should be treated as an attribute macro"
            );
            assert!(
                has_macro_with(&[(attr, true), ("derive(serde::Deserialize)", false)]),
                "cfg_attr({attr}) should be treated as an attribute macro"
            );
        }
        assert!(!has_macro_with(&[
            ("serde(rename_all=\"camelCase\")", false),
            ("derive(serde::Deserialize)", false),
        ]));
        assert!(!has_macro_with(&[
            ("serde(default)", true),
            ("derive(serde::Deserialize)", true),
        ]));
    }
}
