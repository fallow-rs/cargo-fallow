//! The tools: one table with the parameters of each tool and the flag or the
//! position of each parameter in the command.
//!
//! To add a tool for a command, add one entry to [`TOOLS`]. The command
//! checks the values and the conflicts between flags.

use serde_json::{Map, Value, json};

/// The form of the value of a parameter.
#[derive(Debug, Clone, Copy)]
enum Kind {
    /// A text.
    Text,
    /// `true` adds the flag.
    Switch,
    /// A list of texts.
    List,
}

/// How a parameter becomes command arguments.
#[derive(Debug, Clone, Copy)]
enum Place {
    /// `<flag>=<value>`, one time for each value.
    Flag(&'static str),
    /// A plain argument after `--`.
    Positional,
    /// The first value of `--path FROM TO`.
    PathStart,
    /// The last value of `--path FROM TO`.
    PathEnd,
}

#[derive(Debug)]
struct Param {
    name: &'static str,
    kind: Kind,
    place: Place,
    required: bool,
    description: &'static str,
}

impl Param {
    const fn new(name: &'static str, kind: Kind, place: Place, description: &'static str) -> Self {
        Self {
            name,
            kind,
            place,
            required: false,
            description,
        }
    }

    const fn required(mut self) -> Self {
        self.required = true;
        self
    }

    fn schema(&self) -> Value {
        match self.kind {
            Kind::Text => json!({ "type": "string", "description": self.description }),
            Kind::Switch => json!({ "type": "boolean", "description": self.description }),
            Kind::List => json!({
                "type": "array",
                "items": { "type": "string" },
                "description": self.description,
            }),
        }
    }

    /// The values of the parameter. A switch that is on has one empty value.
    fn values(&self, value: &Value) -> Result<Vec<String>, String> {
        let wrong = |expected: &str| Err(format!("`{}` is not {expected}", self.name));
        match (self.kind, value) {
            (Kind::Switch, Value::Bool(false)) => Ok(Vec::new()),
            (Kind::Switch, Value::Bool(true)) => Ok(vec![String::new()]),
            (Kind::Text, Value::String(text)) => Ok(vec![text.clone()]),
            (Kind::List, Value::Array(items)) => items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<_>>()
                .map_or_else(|| wrong("a list of texts"), Ok),
            (Kind::Text, _) => wrong("a text"),
            (Kind::Switch, _) => wrong("true or false"),
            (Kind::List, _) => wrong("a list of texts"),
        }
    }
}

/// The flag for the two ends of an import path.
fn import_path(ends: [Option<String>; 2]) -> Result<Vec<String>, String> {
    match ends {
        [None, None] => Ok(Vec::new()),
        [Some(from), Some(to)] if !from.starts_with('-') && !to.starts_with('-') => {
            Ok(vec!["--path".to_owned(), from, to])
        }
        _ => Err("An import path needs a file, module or crate in `from` and in `to`".to_owned()),
    }
}

/// One tool.
#[derive(Debug)]
pub struct Tool {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    /// The subcommand. `analyze` takes it from its `kind`.
    command: Option<&'static str>,
    params: &'static [Param],
}

/// The parameter of `analyze` that selects the command.
const KIND: &str = "kind";

/// The values of `kind`. The first one is the default and has no subcommand.
const KINDS: [&str; 5] = [
    "combined",
    "dead-code",
    "architecture",
    "duplication",
    "health",
];

const TOOLS: [Tool; 5] = [
    Tool {
        name: "analyze",
        title: "Analyze the workspace",
        description: "Run the static analysis and return its findings and gate outcomes. The \
            default kind `combined` runs each analysis. The other kinds run one: `dead-code` \
            (unused dependencies, files and visibility), `architecture` (boundary rules), \
            `duplication` or `health` (size and complexity).",
        command: None,
        params: &[
            Param::new(
                "changed_since",
                Kind::Text,
                Place::Flag("--changed-since"),
                "Report only the findings in files that changed since this git ref.",
            ),
            Param::new(
                "packages",
                Kind::List,
                Place::Flag("--package"),
                "Report only the findings of these workspace members.",
            ),
            Param::new(
                "baseline",
                Kind::Text,
                Place::Flag("--baseline"),
                "Leave out the findings of this baseline file. A relative path starts at the \
                    folder where the server started.",
            ),
            Param::new(
                "only_analyses",
                Kind::List,
                Place::Flag("--only-analyses"),
                "Run only these analyses. Only for the kind `combined`.",
            ),
            Param::new(
                "skip_analyses",
                Kind::List,
                Place::Flag("--skip-analyses"),
                "Skip these analyses. Only for the kind `combined`.",
            ),
            Param::new(
                "preview",
                Kind::Switch,
                Place::Flag("--preview"),
                "Also run the preview rules. Only for the kind `combined`.",
            ),
            Param::new(
                "only_rules",
                Kind::List,
                Place::Flag("--only-rules"),
                "Report only these rules. Not for the kind `combined`.",
            ),
            Param::new(
                "skip_rules",
                Kind::List,
                Place::Flag("--skip-rules"),
                "Leave out these rules. Not for the kind `combined`.",
            ),
            Param::new(
                "lean",
                Kind::Switch,
                Place::Flag("--lean"),
                "Return a short summary and the findings, without the section of each check.",
            ),
        ],
    },
    Tool {
        name: "inspect",
        title: "Inspect a file or an item",
        description: "Show the items, references, complexity, hotspots and findings of one file \
            or one Rust item. Give `file` or `symbol`.",
        command: Some("inspect"),
        params: &[
            Param::new(
                "file",
                Kind::Text,
                Place::Flag("--file"),
                "A source file, relative to the workspace root.",
            ),
            Param::new(
                "symbol",
                Kind::Text,
                Place::Flag("--symbol"),
                "A Rust item as `crate::path::item` or `path/file.rs:item`.",
            ),
        ],
    },
    Tool {
        name: "guard",
        title: "List the rules for files",
        description: "List the architecture rules that apply to existing or proposed files, \
            before an edit.",
        command: Some("guard"),
        params: &[Param::new(
            "files",
            Kind::List,
            Place::Positional,
            "File paths, relative to the workspace root.",
        )
        .required()],
    },
    Tool {
        name: "trace",
        title: "Trace a symbol, dependency, clone or import path",
        description: "Show the evidence behind a finding. Give one of `symbol`, `dependency` or \
            `clone`, or give `from` and `to` for a shortest import path.",
        command: Some("trace"),
        params: &[
            Param::new(
                "symbol",
                Kind::Text,
                Place::Flag("--symbol"),
                "Show the references to this item, as `crate::path::item` or `path/file.rs:item`.",
            ),
            Param::new(
                "dependency",
                Kind::Text,
                Place::Flag("--dependency"),
                "Show the declarations and the uses of this Cargo dependency.",
            ),
            Param::new(
                "clone",
                Kind::Text,
                Place::Flag("--clone"),
                "Show each copy of the clone group with this fingerprint.",
            ),
            Param::new(
                "from",
                Kind::Text,
                Place::PathStart,
                "The file, module or crate where the import path starts.",
            ),
            Param::new(
                "to",
                Kind::Text,
                Place::PathEnd,
                "The file, module or crate where the import path ends.",
            ),
        ],
    },
    Tool {
        name: "explain",
        title: "Explain a rule",
        description: "Explain a rule: its meaning, an example and the fix.",
        command: Some("explain"),
        params: &[Param::new(
            "rule",
            Kind::Text,
            Place::Positional,
            "The rule name of a finding, for example `unused-dependency`.",
        )
        .required()],
    },
];

/// The tool with this name.
pub fn find(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|tool| tool.name == name)
}

/// The tools in the form of `tools/list`.
pub fn list() -> Vec<Value> {
    TOOLS.iter().map(Tool::describe).collect()
}

impl Tool {
    fn describe(&self) -> Value {
        let mut properties = Map::new();
        if self.command.is_none() {
            properties.insert(
                KIND.to_owned(),
                json!({
                    "type": "string",
                    "enum": KINDS,
                    "default": KINDS[0],
                    "description": "The analysis to run.",
                }),
            );
        }
        for param in self.params {
            properties.insert(param.name.to_owned(), param.schema());
        }
        let required: Vec<&str> = self
            .params
            .iter()
            .filter(|param| param.required)
            .map(|param| param.name)
            .collect();
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        })
    }

    /// The command arguments for these tool arguments. A value never becomes
    /// a flag of its own: it stands after `=` or after `--`.
    pub fn args(&self, arguments: &Map<String, Value>) -> Result<Vec<String>, String> {
        self.check_names(arguments)?;
        let mut out: Vec<String> = self
            .subcommand(arguments)?
            .map(str::to_owned)
            .into_iter()
            .collect();
        let mut positional = Vec::new();
        let mut path = [None, None];
        for param in self.params {
            let values = match arguments.get(param.name) {
                Some(value) => param.values(value)?,
                None => Vec::new(),
            };
            if param.required && values.is_empty() {
                return Err(format!("`{}` needs `{}`", self.name, param.name));
            }
            match (param.place, param.kind) {
                (Place::Flag(flag), Kind::Switch) => {
                    out.extend(values.iter().map(|_| flag.to_owned()));
                }
                (Place::Flag(flag), _) => {
                    out.extend(values.iter().map(|value| format!("{flag}={value}")));
                }
                (Place::Positional, _) => positional.extend(values),
                (Place::PathStart, _) => path[0] = values.into_iter().next(),
                (Place::PathEnd, _) => path[1] = values.into_iter().next(),
            }
        }
        out.extend(import_path(path)?);
        if !positional.is_empty() {
            out.push("--".to_owned());
            out.append(&mut positional);
        }
        Ok(out)
    }

    fn check_names(&self, arguments: &Map<String, Value>) -> Result<(), String> {
        for name in arguments.keys() {
            let known = self.params.iter().any(|param| param.name == name)
                || (self.command.is_none() && name == KIND);
            if !known {
                return Err(format!("`{}` has no parameter `{name}`", self.name));
            }
        }
        Ok(())
    }

    fn subcommand(&self, arguments: &Map<String, Value>) -> Result<Option<&'static str>, String> {
        if self.command.is_some() {
            return Ok(self.command);
        }
        let wanted = match arguments.get(KIND) {
            None => return Ok(None),
            Some(value) => value.as_str().unwrap_or_default(),
        };
        let kind = KINDS
            .into_iter()
            .find(|kind| *kind == wanted)
            .ok_or_else(|| format!("`{KIND}` is not one of: {}", KINDS.join(", ")))?;
        Ok((kind != KINDS[0]).then_some(kind))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(tool: &str, arguments: &Value) -> Option<Result<Vec<String>, String>> {
        Some(find(tool)?.args(arguments.as_object()?))
    }

    #[test]
    fn a_value_that_looks_like_a_flag_stays_a_value() {
        assert_eq!(
            args(
                "analyze",
                &json!({ "kind": "health", "packages": ["--fix", "b"], "lean": true })
            ),
            Some(Ok(["health", "--package=--fix", "--package=b", "--lean"]
                .map(str::to_owned)
                .to_vec()))
        );
        assert_eq!(
            args("guard", &json!({ "files": ["--output-file=x"] })),
            Some(Ok(["guard", "--", "--output-file=x"]
                .map(str::to_owned)
                .to_vec()))
        );
        for arguments in [
            json!({ "from": "a", "to": "--output-file=x" }),
            json!({ "from": "a" }),
        ] {
            assert!(
                args("trace", &arguments).is_some_and(|args| args.is_err()),
                "{arguments}"
            );
        }
    }
}
