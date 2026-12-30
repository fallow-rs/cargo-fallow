/**
 * The source edits that the judge applies: the change that a finding asks for.
 * Each function returns the new text, or null when it cannot make the edit. A
 * person then judges the finding.
 */

const VISIBILITY = /pub(?:\s*\([^)]*\))?\s+/gu;

/** The count of brackets that `text` leaves open, without strings and comments. */
const openBrackets = (text) => {
  const code = text.replace(/"(?:[^"\\]|\\.)*"|'[^']*'/gu, "").replace(/#.*$/u, "");
  return (code.match(/[[{]/gu) ?? []).length - (code.match(/[\]}]/gu) ?? []).length;
};

/** The name before a dotted key, for example `foo` of `foo.workspace = true`. */
const dottedName = (line) => line?.match(/^\s*("[^"]+"|[\w-]+)\s*\./u)?.[1];

/** The range of lines of the manifest entry that starts at line index `at`. */
const entryRange = (lines, at) => {
  const name = dottedName(lines[at]);
  if (name) {
    let start = at;
    let end = at + 1;
    while (start > 0 && dottedName(lines[start - 1]) === name) start -= 1;
    let open = openBrackets(lines[at]);
    while (end < lines.length && (open > 0 || dottedName(lines[end]) === name)) {
      open += openBrackets(lines[end]);
      end += 1;
    }
    return [start, end];
  }
  if (/^\s*\[/u.test(lines[at])) {
    let end = at + 1;
    while (end < lines.length && !/^\s*\[/u.test(lines[end])) end += 1;
    return [at, end];
  }
  let end = at + 1;
  let open = openBrackets(lines[at]);
  while (open > 0 && end < lines.length) {
    open += openBrackets(lines[end]);
    end += 1;
  }
  return [at, end];
};

/** Removes the dependency entry on `line` of a manifest. */
export const removeEntry = (text, line) => {
  const lines = text.split("\n");
  if (!lines[line - 1]?.trim()) return null;
  const [start, end] = entryRange(lines, line - 1);
  return [...lines.slice(0, start), ...lines.slice(end)].join("\n");
};

/** Moves the dependency entry on `line` to the dev-dependencies of its target. */
export const moveToDev = (text, line) => {
  const lines = text.split("\n");
  const at = line - 1;
  if (!lines[at]?.trim()) return null;
  const [start, end] = entryRange(lines, at);
  const entry = lines.slice(start, end);
  const rest = [...lines.slice(0, start), ...lines.slice(end)];
  const toDev = (header) => header.replace(/\bdependencies\b/u, "dev-dependencies");
  if (/^\s*\[/u.test(entry[0])) {
    return [...rest, toDev(entry[0]), ...entry.slice(1), ""].join("\n");
  }
  const header = lines.slice(0, start).findLast((text_) => /^\s*\[/u.test(text_));
  if (header === undefined || !/\bdependencies\b/u.test(header)) return null;
  const devHeader = toDev(header.replace(/\s*#.*$/u, "")).trim();
  const existing = rest.findIndex((text_) => text_.replace(/\s*#.*$/u, "").trim() === devHeader);
  if (existing === -1) return [...rest, devHeader, ...entry, ""].join("\n");
  return [...rest.slice(0, existing + 1), ...entry, ...rest.slice(existing + 1)].join("\n");
};

/** The last visibility keyword before the name at `column` (1-based) of a line. */
const visibilityBefore = (text, column) =>
  [...text.slice(0, column - 1).matchAll(VISIBILITY)].at(-1);

/**
 * Gives the item at `line` and `column` the visibility `wanted`, for example
 * `pub(crate)`. An empty text makes the item private. Several items can be on
 * one line, so the caller edits from the last column to the first.
 */
export const setVisibility = (text, { line, column }, wanted) => {
  const lines = text.split("\n");
  const source = lines[line - 1];
  // A group shares one keyword, so an edit changes each name of the group.
  if (source === undefined || !column || /\buse\b[^;]*\{/u.test(source)) return null;
  const found = visibilityBefore(source, column);
  if (!found) return null;
  const keyword = wanted === "" ? "" : `${wanted} `;
  lines[line - 1] =
    source.slice(0, found.index) + keyword + source.slice(found.index + found[0].length);
  return lines.join("\n");
};

/** Puts `#[cfg(test)]` before the item at `line` and `column`. */
export const markTestOnly = (text, { line, column }) => {
  const lines = text.split("\n");
  const source = lines[line - 1];
  if (source === undefined || !column) return null;
  const start = visibilityBefore(source, column)?.index ?? source.search(/\S/u);
  lines[line - 1] = `${source.slice(0, start)}#[cfg(test)] ${source.slice(start)}`;
  return lines.join("\n");
};

/** The visibility in the message of a finding, or null when it names none. */
export const wantedVisibility = (message) => {
  if (/\bmake (?:it|the \S+) private\./iu.test(message)) return "";
  return message.match(/\bmake (?:it|the \S+) `(pub\([^`]*\))`/iu)?.[1] ?? null;
};

/** Applies the change that `finding` asks for to the text of its file. */
export const applyFinding = (text, finding) => {
  const { rule, message, location } = finding;
  if (rule === "misplaced-dependency") {
    return /to \[(?:.*\.)?dev-dependencies\]/u.test(message)
      ? moveToDev(text, location.line)
      : null;
  }
  if (finding.check === "deps") return removeEntry(text, location.line);
  // A variant has no visibility keyword, so the edit would change the enum.
  if (/\bthe variant `/u.test(message)) return null;
  if (rule === "dead-public") return setVisibility(text, location, "pub(crate)");
  if (/Only test code uses/u.test(message)) return markTestOnly(text, location);
  const wanted = wantedVisibility(message);
  return wanted === null ? null : setVisibility(text, location, wanted);
};
