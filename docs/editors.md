# Editors

`cargo fallow lsp` is a language server. It shows the findings of the combined
analysis as diagnostics, next to those of rust-analyzer. It communicates on stdin
and stdout. Install [cargo-fallow](../README.md#install) so that `cargo-fallow`
is on the `PATH` of the editor.

- The analysis starts when the workspace opens and after each save. It reads
  the files on disk, so text that is not saved does not count.
- The server uses the first folder of the window that has a `Cargo.toml` in it
  or above it, and the Cargo configuration of that folder. To select another
  workspace, add `--manifest-path <PATH>`.
- A quick fix removes an unused dependency or narrows a visibility, the same
  edit as [`cargo fallow fix`](fix.md). The editor does not run the
  `cargo check` of `fix`, so build the workspace after the edit.
- A dependency edit that needs `cargo check` to judge it has no quick fix.
- Another quick fix adds a [suppression comment](adoption.md#suppressions).
- A file with text that is not saved has no quick fixes and gets no new
  diagnostics. Until the save, the editor keeps the earlier ones and moves them
  with the text. A file that opens with such text has none.
- A client that changes the line endings of a file when it opens it gets no quick
  fixes for that file.
- A request for quick fixes waits for the running analysis. After an analysis
  that failed, there are no quick fixes until one succeeds.
- The server accepts `--only-analyses`, `--skip-analyses`, `--preview`,
  `--package`, `--baseline`, `--changed-since` and `--offline`. Add them after
  `lsp`. The configuration in `Cargo.toml` applies too.

## VS Code

VS Code starts a language server only from an extension. Use an extension for
any server, for example
[Generic LSP Client](https://marketplace.visualstudio.com/items?itemName=zsol.vscode-glspc).
Install it, and add this to `.vscode/settings.json`:

```json
{
  "glspc.server.command": "cargo-fallow",
  "glspc.server.commandArguments": ["lsp"],
  "glspc.server.languageId": ["rust", "toml"]
}
```

Run the command `Generic LSP Client: Restart server` after a change of the
settings.

## Neovim

Neovim 0.11 or later has the client. Add this to `init.lua`:

```lua
vim.lsp.config("cargo_fallow", {
  cmd = { "cargo-fallow", "lsp" },
  filetypes = { "rust", "toml" },
  root_markers = { "Cargo.lock", "Cargo.toml" },
})
vim.lsp.enable("cargo_fallow")
```

Run `:checkhealth vim.lsp` to see the server. `gra` opens the quick fixes.

## Zed

Zed starts a new language server only from an extension. Make a folder with
these three files:

```toml
# extension.toml
id = "cargo-fallow"
name = "cargo-fallow"
version = "0.1.0"
schema_version = 1
authors = ["You"]
description = "Findings of cargo fallow"

[language_servers.cargo-fallow]
name = "cargo-fallow"
languages = ["Rust"]
```

```toml
# Cargo.toml
[package]
name = "cargo-fallow-zed"
version = "0.1.0"
edition = "2021"

[lib]
crate-type = ["cdylib"]

[dependencies]
zed_extension_api = "0.7"
```

```rust
// src/lib.rs
use zed_extension_api as zed;

struct CargoFallow;

impl zed::Extension for CargoFallow {
    fn new() -> Self {
        Self
    }

    fn language_server_command(
        &mut self,
        _id: &zed::LanguageServerId,
        worktree: &zed::Worktree,
    ) -> zed::Result<zed::Command> {
        Ok(zed::Command {
            command: worktree
                .which("cargo-fallow")
                .ok_or("cargo-fallow is not on the PATH")?,
            args: vec!["lsp".to_owned()],
            env: worktree.shell_env(),
        })
    }
}

zed::register_extension!(CargoFallow);
```

Run the action `zed: install dev extension` and select the folder. If you set
`language_servers` for Rust, keep `"..."` in the list.

## JetBrains IDEs

In RustRover, IntelliJ IDEA or CLion, install the plugin
[LSP4IJ](https://plugins.jetbrains.com/plugin/23257-lsp4ij).

1. Open **Settings | Languages & Frameworks | Language Servers (LSP4IJ)** and
   select **+**.
2. Set **Name** to `cargo-fallow` and **Command** to `cargo-fallow lsp`.
3. In **Mappings | File name patterns**, add `*.rs` with the language ID `rust`
   and `Cargo.toml` with the language ID `toml`.
4. Select **OK** and open a Rust file.

## MCP server

[`cargo fallow mcp`](mcp.md) gives the analyses to a chat or an assistant of
the editor.

| Editor | Place | Entry |
| --- | --- | --- |
| VS Code | `.mcp.json` in the workspace root | `{ "mcpServers": { "cargo-fallow": { "type": "stdio", "command": "cargo-fallow", "args": ["mcp"] } } }` |
| Zed | `settings.json` | `{ "context_servers": { "cargo-fallow": { "command": "cargo-fallow", "args": ["mcp"], "env": {} } } }` |
| JetBrains | The MCP settings of the assistant plugin | `{ "mcpServers": { "cargo-fallow": { "command": "cargo-fallow", "args": ["mcp"] } } }` |
| Neovim | The settings of the MCP plugin | The command `cargo-fallow` with the argument `mcp` |
