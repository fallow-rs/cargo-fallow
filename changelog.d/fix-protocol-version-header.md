### Fixed

- Each JSON report of an analysis command now writes `protocol_version` (`1`) as
  its first member. The MCP server of fallow 4.0.0 then accepts the report.
  Before, `fallow mcp-server` refused each report with
  `FALLOW_MCP_PROTOCOL_MISMATCH`.
