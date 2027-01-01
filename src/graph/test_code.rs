//! Which code exists only in a test build.

use crate::graph::{Graph, Import, ModuleId};

/// True when `import` is in a test file, in a test module, or gated by a test-only `cfg`.
pub fn import_is_test(graph: &Graph, import: &Import) -> bool {
    import.test_only
        || is_test_module(graph, import.module)
        || import.cfg.iter().any(|cfg| requires_test(cfg))
}

/// True when the module or a parent module exists only in test builds.
pub fn is_test_module(graph: &Graph, module: ModuleId) -> bool {
    let mut current = Some(module);
    while let Some(id) = current {
        if graph.modules[id]
            .item
            .is_some_and(|item| graph.items[item].test_only)
        {
            return true;
        }
        current = graph.modules[id].parent;
    }
    false
}

/// True when a `cfg` condition with no whitespace holds only in a test build:
/// `test`, or `all(..)` with such a part.
pub fn requires_test(condition: &str) -> bool {
    condition == "test"
        || condition
            .strip_prefix("all(")
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(|list| {
                crate::attrs::split_list(list)
                    .into_iter()
                    .any(requires_test)
            })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_condition_holds_only_in_a_test_build_when_each_build_needs_test() {
        for condition in [
            "test",
            "all(test,feature=\"a\")",
            "all(unix,all(test,windows))",
        ] {
            assert!(requires_test(condition), "{condition}");
        }
        for condition in [
            "unix",
            "any(test,unix)",
            "not(test)",
            "all(unix,feature=\"test\")",
        ] {
            assert!(!requires_test(condition), "{condition}");
        }
    }
}
