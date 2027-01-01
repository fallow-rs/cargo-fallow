//! Writes one source file with a runtime switch at each enabled site.
//!
//! The module splices on exact text ranges and never prints the syntax tree,
//! so all other text stays the same. A site becomes one match expression:
//!
//! ```text
//! (match crate::__fallow_schema::active() { 17_u64 => (a != b), _ => (a == b) })
//! ```
//!
//! Only one mutant is active in a process. So a mutant arm holds the plain
//! original operands, and only the default arm holds the switches of nested
//! sites. The text then grows with the nesting depth, not exponentially.
//!
//! A plain switch can change the code around it. [`SwitchForm`] then selects a tuple in
//! each arm, or a `match` on the borrowed operands around the switch:
//!
//! ```text
//! ((match crate::__fallow_schema::active() { 17_u64 => (a - b,), _ => (a + b,) }).0)
//! (match (&(a), &(b), ) { (l, r) => match crate::__fallow_schema::active() {
//!     17_u64 => (*l != *r), _ => (*l == *r) } })
//! ```

use std::collections::BTreeSet;
use std::fmt::Write;
use std::ops::Range;

use ra_ap_parser::{LexedStr, SyntaxKind};

use crate::mutation::sites::{Group, Mutant, Shape, Site};
use crate::mutation::switch_form::{COND, LEFT, RIGHT, SwitchForm, is_line_doc_comment};
use crate::parse::Edition;

/// A byte range of the generated text that belongs to one site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    /// The range in the generated text.
    pub range: Range<usize>,
    /// The index of the site in the file.
    pub site: usize,
    /// The mutant of an arm, or `None` for the whole switch.
    pub mutant: Option<u64>,
}

/// A generated source file and the owner of each byte range.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rendered {
    /// The generated text.
    pub text: String,
    /// The regions, in the order that the writer closed them.
    pub regions: Vec<Region>,
}

/// The part of the generated text that a compiler error points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// One mutant arm.
    Arm(u64),
    /// The switch of one site, outside each mutant arm.
    Site(usize),
}

impl Rendered {
    /// The smallest region that holds the whole span.
    pub fn owner_of(&self, span: Range<usize>) -> Option<Owner> {
        let region = self
            .regions
            .iter()
            .filter(|region| region.range.start <= span.start && span.end <= region.range.end)
            .min_by_key(|region| region.range.len())?;
        Some(region.mutant.map_or(Owner::Site(region.site), Owner::Arm))
    }

    /// The offset in the original source of an offset in the generated text. An
    /// offset inside a switch gives the start of its site. `sites` holds the sites
    /// of the file.
    pub fn original_offset(&self, sites: &[Site], offset: usize) -> usize {
        // The lengths of the outermost switches before the offset, in each text.
        let (mut generated, mut original) = (0, 0);
        // The writer closes a switch after the switches inside it. So in reverse order,
        // an outer switch comes before them, and they do not start before it.
        let mut next = usize::MAX;
        for region in self.regions.iter().rev() {
            if region.mutant.is_some() || region.range.start >= next {
                continue;
            }
            next = region.range.start;
            let site = &sites[region.site].range;
            if region.range.contains(&offset) {
                return site.start;
            }
            if region.range.end <= offset {
                generated += region.range.len();
                original += site.len();
            }
        }
        offset - generated + original
    }
}

/// The call that reads the active mutant. `crate::` works in each edition.
const ACTIVE_CALL: &str = "crate::__fallow_schema::active()";

/// The file descriptor that holds the record of the active mutant.
#[cfg(unix)]
pub const MUTANT_FD: u32 = 9;

/// The first bytes of the record of the active mutant.
#[cfg(unix)]
pub const RECORD_PREFIX: &str = "fallow-mutant:";

/// The record of a mutant: the prefix and 16 hexadecimal digits.
#[cfg(unix)]
pub fn mutant_record(mutant: u64) -> String {
    format!("{RECORD_PREFIX}{mutant:016x}")
}

/// The helper. The runner opens a file that holds the mutant id on a fixed file
/// descriptor, and each child process inherits the descriptor.
///
/// A value from the environment is not enough: a test can clear the environment,
/// so the mutant is silently off, and `env::var` allocates, so a test that counts
/// allocations fails, and a site in a global allocator waits for itself. This read
/// allocates nothing and needs no unsafe code. A descriptor that is not a file of
/// the right size is no mutant, so a read cannot block on another pipe.
///
/// The helper takes each name from an `extern crate` item in its own module:
/// that works in a `#![no_std]` crate and in a crate with
/// `#![no_implicit_prelude]`. A record that does not parse stops the process:
/// a silent fallback to 0 runs the baseline, and that reports the mutant as a
/// survivor.
const HELPER: &str = r#"
#[doc(hidden)]
#[allow(dead_code, missing_docs, unreachable_pub, unused_extern_crates, unused_qualifications)]
mod __fallow_schema {
    extern crate std as fallow_std;
    use self::fallow_std::sync::atomic::{AtomicU64, Ordering};
    const UNREAD: u64 = u64::MAX;
    static ACTIVE: AtomicU64 = AtomicU64::new(UNREAD);
    #[inline]
    pub(crate) fn active() -> u64 {
        let known = ACTIVE.load(Ordering::Relaxed);
        if known != UNREAD {
            return known;
        }
        let read = read_active();
        ACTIVE.store(read, Ordering::Relaxed);
        read
    }
    #[cfg(unix)]
    fn read_active() -> u64 {
        const PREFIX: &[u8] = b"fallow-mutant:";
        const SIZE: usize = 30;
        const PATH: &str = "/dev/fd/9";
        const EBADF: i32 = 9;
        let file = match self::fallow_std::fs::metadata(PATH) {
            self::fallow_std::result::Result::Ok(data) => {
                if !data.is_file() || data.len() != SIZE as u64 {
                    return 0;
                }
                match self::fallow_std::fs::File::open(PATH) {
                    self::fallow_std::result::Result::Ok(file) => file,
                    self::fallow_std::result::Result::Err(_) => invalid(),
                }
            }
            // On macOS this lookup can fail with EBADF while another process does
            // the same lookup, also when the descriptor is open. An open of the
            // path does not fail in that case. It makes a copy of the descriptor
            // and does not wait for a writer. On Linux a closed descriptor gives
            // ENOENT, so this branch does not open a pipe there.
            self::fallow_std::result::Result::Err(error) if error.raw_os_error() == self::fallow_std::option::Option::Some(EBADF) => {
                match self::fallow_std::fs::File::open(PATH) {
                    self::fallow_std::result::Result::Ok(file) => file,
                    self::fallow_std::result::Result::Err(_) => return 0,
                }
            }
            self::fallow_std::result::Result::Err(_) => return 0,
        };
        match file.metadata() {
            self::fallow_std::result::Result::Ok(data) => {
                if !data.is_file() || data.len() != SIZE as u64 {
                    return 0;
                }
            }
            self::fallow_std::result::Result::Err(_) => invalid(),
        }
        let mut bytes = [0_u8; SIZE];
        let read = self::fallow_std::os::unix::fs::FileExt::read_exact_at(&file, &mut bytes, 0);
        if read.is_err() {
            invalid();
        }
        if bytes[..PREFIX.len()] != *PREFIX {
            return 0;
        }
        match self::fallow_std::str::from_utf8(&bytes[PREFIX.len()..]) {
            self::fallow_std::result::Result::Ok(text) => match u64::from_str_radix(text, 16) {
                self::fallow_std::result::Result::Ok(id) => id,
                self::fallow_std::result::Result::Err(_) => invalid(),
            },
            self::fallow_std::result::Result::Err(_) => invalid(),
        }
    }
    #[cfg(not(unix))]
    fn read_active() -> u64 {
        match self::fallow_std::env::var("FALLOW_MUTANT") {
            self::fallow_std::result::Result::Ok(value) => {
                match u64::from_str_radix(&value, 16) {
                    self::fallow_std::result::Result::Ok(id) => id,
                    self::fallow_std::result::Result::Err(_) => invalid(),
                }
            }
            self::fallow_std::result::Result::Err(self::fallow_std::env::VarError::NotPresent) => 0,
            self::fallow_std::result::Result::Err(_) => invalid(),
        }
    }
    fn invalid() -> ! {
        self::fallow_std::eprintln!("cargo-fallow: the record of the active mutant is not valid");
        self::fallow_std::process::abort()
    }
}
"#;

/// What a mutant arm holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The mutated expression.
    Schema,
    /// A name that does not exist. The compiler reports each such name in the
    /// code that it compiles, so the report shows which mutants a build reads.
    /// A mutant under a `cfg` that is off gives no error, so a clean compile
    /// says nothing about that mutant.
    Probe,
}

/// The start of a name in a [`Mode::Probe`] arm. The mutant id follows.
pub const PROBE_PREFIX: &str = "__fallow_probe_";

/// Writes the file with the mutants in `enabled`. A site with no enabled mutant
/// stays plain text. Pass `is_root` for a crate root file when any mutant of the
/// crate is enabled. The helper goes at the end of the file, so the first line of
/// the file stays the first line, also when that line is a shebang.
pub fn render(
    original: &str,
    sites: &[Site],
    enabled: &BTreeSet<u64>,
    is_root: bool,
    mode: Mode,
    edition: Edition,
) -> Rendered {
    let tree = build_tree(sites, enabled);
    let mut writer = Writer {
        mode,
        edition,
        original,
        sites,
        enabled,
        out: Rendered::default(),
    };
    writer.range(0..original.len(), &tree);
    if is_root {
        writer.out.text.push_str(HELPER);
    }
    writer.out
}

/// An enabled site with the enabled sites inside it.
struct Node {
    site: usize,
    children: Vec<Node>,
}

/// Builds the nesting of the enabled sites. `sites` has the outer sites first.
fn build_tree(sites: &[Site], enabled: &BTreeSet<u64>) -> Vec<Node> {
    let mut roots = Vec::new();
    let mut open: Vec<Node> = Vec::new();
    let is_enabled = |site: &Site| site.mutants.iter().any(|m| enabled.contains(&m.id));
    for (index, site) in sites.iter().enumerate().filter(|(_, s)| is_enabled(s)) {
        while open.last().is_some_and(|top| {
            sites[top.site].range.end < site.range.end
                || sites[top.site].range.end <= site.range.start
        }) {
            close_top(&mut open, &mut roots);
        }
        open.push(Node {
            site: index,
            children: Vec::new(),
        });
    }
    while !open.is_empty() {
        close_top(&mut open, &mut roots);
    }
    roots
}

fn close_top(open: &mut Vec<Node>, roots: &mut Vec<Node>) {
    let Some(node) = open.pop() else {
        return;
    };
    open.last_mut()
        .map_or(&mut *roots, |parent| &mut parent.children)
        .push(node);
}

struct Writer<'a> {
    mode: Mode,
    edition: Edition,
    original: &'a str,
    sites: &'a [Site],
    enabled: &'a BTreeSet<u64>,
    out: Rendered,
}

impl Writer<'_> {
    fn push(&mut self, range: Range<usize>) {
        self.out.text.push_str(&self.original[range]);
    }

    /// Writes the original text of `range` with each node in it as a switch.
    fn range(&mut self, range: Range<usize>, nodes: &[Node]) {
        let mut cursor = range.start;
        for node in nodes {
            let site_range = self.sites[node.site].range.clone();
            self.push(cursor..site_range.start);
            self.switch(node);
            cursor = site_range.end;
        }
        self.push(cursor..range.end);
    }

    fn switch(&mut self, node: &Node) {
        let sites = self.sites;
        let site = &sites[node.site];
        if let Shape::ArmGuard { pattern_end, guard } = site.shape {
            self.arm_guard(node, pattern_end, guard);
            return;
        }
        let start = self.out.text.len();
        // A function body must stay a block.
        let block = site.shape == Shape::Block;
        self.out.text.push_str(if block { "{ " } else { "" });
        let (open, close) = match &site.form {
            SwitchForm::Plain => ("(", " })"),
            SwitchForm::Tuple => ("((", " }).0)"),
            SwitchForm::Condition => {
                self.out.text.push_str("(match (");
                self.range(site.range.clone(), &node.children);
                // A write to a `String` cannot fail.
                let _ = write!(self.out.text, ") {{ {COND} => ");
                ("", " } })")
            }
            SwitchForm::Operands { left, right, .. } => {
                self.operands(&site.range, left, right, &node.children);
                ("", " } })")
            }
            SwitchForm::Rebuild => {
                self.range(site.range.clone(), &node.children);
                return;
            }
        };
        self.out.text.push_str(open);
        self.out.text.push_str("match ");
        self.out.text.push_str(ACTIVE_CALL);
        self.out.text.push_str(" { ");
        for mutant in site.mutants.iter().filter(|m| self.enabled.contains(&m.id)) {
            self.arm(node.site, mutant);
        }
        // An arm that starts with a block ends after that block, so `unsafe { x }
        // == 1` needs parentheses. Each arm gets them, so no rule can miss one.
        self.out.text.push_str("_ => (");
        match &site.form {
            SwitchForm::Operands { operator, .. } => {
                let operator = &self.original[operator.clone()];
                self.out.text.push_str(&comparison(operator));
            }
            SwitchForm::Condition => {
                self.out.text.push_str(COND);
            }
            SwitchForm::Plain | SwitchForm::Tuple | SwitchForm::Rebuild => {
                self.range(site.range.clone(), &node.children);
            }
        }
        self.out.text.push_str(arm_end(site));
        self.out.text.push_str(close);
        self.out.text.push_str(if block { " }" } else { "" });
        self.out.regions.push(Region {
            range: start..self.out.text.len(),
            site: node.site,
            mutant: None,
        });
    }

    /// Starts a `match` on the operands around the switch. Their temporary values then
    /// live as long as in the source. The code below the switch keeps its lines.
    fn operands(
        &mut self,
        site: &Range<usize>,
        left: &Range<usize>,
        right: &Range<usize>,
        children: &[Node],
    ) {
        let (sites, original) = (self.sites, self.original);
        self.out.text.push_str("(match (");
        for (operand, before) in [
            (left, site.start..left.start),
            (right, left.end..right.start),
        ] {
            let lines = original[before].matches('\n').count();
            self.out.text.push_str(&"\n".repeat(lines));
            self.out.text.push_str("&(");
            let inside: Vec<&Node> = children
                .iter()
                .filter(|child| operand.contains(&sites[child.site].range.start))
                .collect();
            self.range_of_nodes(operand.clone(), &inside);
            self.out.text.push_str("), ");
        }
        // A write to a `String` cannot fail.
        let _ = write!(self.out.text, ") {{ ({LEFT}, {RIGHT}) => ");
    }

    /// Writes a match arm with a guard that is false when one of its mutants is
    /// active: `pat if ID != M && (guard) => body`. The arm then takes no value,
    /// and that is the same as a deleted arm.
    fn arm_guard(&mut self, node: &Node, pattern_end: usize, guard: Option<(usize, usize)>) {
        let site = &self.sites[node.site];
        let start = self.out.text.len();
        self.push(site.range.start..pattern_end);
        self.out.text.push_str(" if ");
        let mut first = true;
        for mutant in site.mutants.iter().filter(|m| self.enabled.contains(&m.id)) {
            if !first {
                self.out.text.push_str(" && ");
            }
            first = false;
            let at = self.out.text.len();
            // A write to a `String` cannot fail.
            let _ = match self.mode {
                Mode::Probe => write!(self.out.text, "{PROBE_PREFIX}{:x}", mutant.id),
                Mode::Schema => write!(self.out.text, "{ACTIVE_CALL} != {:#x}_u64", mutant.id),
            };
            self.out.regions.push(Region {
                range: at..self.out.text.len(),
                site: node.site,
                mutant: Some(mutant.id),
            });
        }
        let rest_start = match guard {
            Some((guard_start, guard_end)) => {
                let inside: Vec<&Node> = node
                    .children
                    .iter()
                    .filter(|child| self.sites[child.site].range.start < guard_end)
                    .collect();
                let lines = self.original[pattern_end..guard_start]
                    .matches('\n')
                    .count();
                self.out.text.push_str(" && (");
                self.out.text.push_str(&"\n".repeat(lines));
                self.range_of_nodes(guard_start..guard_end, &inside);
                self.out.text.push(')');
                guard_end
            }
            None => pattern_end,
        };
        let after: Vec<&Node> = node
            .children
            .iter()
            .filter(|child| self.sites[child.site].range.start >= rest_start)
            .collect();
        self.range_of_nodes(rest_start..site.range.end, &after);
        self.out.regions.push(Region {
            range: start..self.out.text.len(),
            site: node.site,
            mutant: None,
        });
    }

    /// The same as [`Self::range`] for a list of references.
    fn range_of_nodes(&mut self, range: Range<usize>, nodes: &[&Node]) {
        let mut cursor = range.start;
        for node in nodes {
            let site_range = self.sites[node.site].range.clone();
            self.push(cursor..site_range.start);
            self.switch(node);
            cursor = site_range.end;
        }
        self.push(cursor..range.end);
    }

    fn arm(&mut self, index: usize, mutant: &Mutant) {
        let site = &self.sites[index];
        let start = self.out.text.len();
        // A write to a `String` cannot fail.
        let _ = write!(self.out.text, "{:#x}_u64 => (", mutant.id);
        match self.mode {
            Mode::Probe => {
                let _ = write!(self.out.text, "{PROBE_PREFIX}{:x}", mutant.id);
            }
            Mode::Schema => {
                let text = match site.form {
                    SwitchForm::Operands { .. } => comparison(mutant.replacement),
                    SwitchForm::Condition => format!("!{COND}"),
                    SwitchForm::Plain | SwitchForm::Tuple | SwitchForm::Rebuild => {
                        let text = mutated_text(self.original, site, mutant);
                        flatten_arm(&text, self.edition).unwrap_or(text)
                    }
                };
                self.out.text.push_str(&text);
            }
        }
        self.out.text.push_str(arm_end(site));
        self.out.regions.push(Region {
            range: start..self.out.text.len(),
            site: index,
            mutant: Some(mutant.id),
        });
        self.out.text.push_str(", ");
    }
}

/// The comparison in an arm of [`SwitchForm::Operands`].
fn comparison(operator: &str) -> String {
    format!("*{LEFT} {operator} *{RIGHT}")
}

/// The text after the expression of an arm.
fn arm_end(site: &Site) -> &'static str {
    if site.form == SwitchForm::Tuple {
        ",)"
    } else {
        ")"
    }
}

/// The text of a site with the mutant applied. A nested site stays plain.
pub fn mutated_text(original: &str, site: &Site, mutant: &Mutant) -> String {
    let text = mutant.text.as_deref().unwrap_or_default();
    match site.shape {
        Shape::Splice { start, end } => {
            let left = &original[site.range.start..start];
            let right = &original[end..site.range.end];
            match mutant.group {
                Some(Group::Operands) => Group::Operands.render(left, text, right),
                // The switch already puts parentheses around each arm.
                _ => format!("{left}{text}{right}"),
            }
        }
        Shape::Block => text.to_owned(),
        // The writer of an arm writes no mutated text.
        Shape::ArmGuard { .. } => String::new(),
        Shape::Condition => format!("!({})", &original[site.range.clone()]),
        Shape::Binary {
            lhs_end,
            operator_start,
            operator_end,
            rhs_start,
        } => {
            let lhs = &original[site.range.start..lhs_end];
            let before = if lhs_end == operator_start {
                " "
            } else {
                &original[lhs_end..operator_start]
            };
            let after = if operator_end == rhs_start {
                " "
            } else {
                &original[operator_end..rhs_start]
            };
            let rhs = &original[rhs_start..site.range.end];
            // `x as usize < y` is a syntax error: the parser reads `<` as the
            // start of generic arguments.
            if mutant.replacement == "<" {
                format!("({lhs}){before}<{after}{rhs}")
            } else {
                format!("{lhs}{before}{}{after}{rhs}", mutant.replacement)
            }
        }
    }
}

/// Removes line breaks and comments from a mutant arm so the arm stays on one line.
/// Returns `None` when a line doc comment or a non-trivia token such as a multiline
/// string literal holds a line break.
fn flatten_arm(text: &str, edition: Edition) -> Option<String> {
    if !text.contains('\n') {
        return Some(text.to_owned());
    }
    let lexed = LexedStr::new(edition, text);
    let mut out = String::with_capacity(text.len());
    for index in 0..lexed.len() {
        let kind = lexed.kind(index);
        let slice = lexed.text(index);
        if kind == SyntaxKind::WHITESPACE {
            if slice.contains('\n') {
                out.push(' ');
            } else {
                out.push_str(slice);
            }
        } else if is_line_doc_comment(slice) {
            return None;
        } else if kind == SyntaxKind::COMMENT {
            out.push(' ');
        } else if slice.contains('\n') {
            return None;
        } else {
            out.push_str(slice);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mutation::sites::{FileSites, find_sites};
    use crate::parse::Edition;

    fn parse(source: &str) -> FileSites {
        let Ok(found) = find_sites(source, Edition::Edition2021, "src/lib.rs") else {
            panic!("the source parses");
        };
        found
    }

    fn all_ids(sites: &[Site]) -> BTreeSet<u64> {
        sites
            .iter()
            .flat_map(|site| site.mutants.iter().map(|m| m.id))
            .collect()
    }

    fn render_all(source: &str) -> (Rendered, Vec<Site>) {
        let found = parse(source);
        let enabled = all_ids(&found.sites);
        (
            render(
                source,
                &found.sites,
                &enabled,
                false,
                Mode::Schema,
                Edition::Edition2021,
            ),
            found.sites,
        )
    }

    /// Replaces each id in `text` with its position in `sites`, so the
    /// expected text stays readable.
    fn readable(text: &str, sites: &[Site]) -> String {
        let mut text = text.to_owned();
        let ids = sites.iter().flat_map(|site| site.mutants.iter());
        for (index, mutant) in ids.enumerate() {
            text = text.replace(&format!("0x{:x}_u64", mutant.id), &format!("M{index}"));
        }
        text.replace("crate::__fallow_schema::active()", "ID")
    }

    /// Renders the sites of the rebuild operators in `source`, each one enabled.
    fn render_rewrites(source: &str) -> (String, Vec<Site>) {
        let Ok(found) =
            crate::mutation::rewrites::find_rewrites(source, Edition::Edition2021, "src/lib.rs")
        else {
            panic!("the source parses");
        };
        let sites = crate::mutation::rewrites::schema_sites(&found.rewrites);
        let enabled = all_ids(&sites);
        let out = render(
            source,
            &sites,
            &enabled,
            false,
            Mode::Schema,
            Edition::Edition2021,
        );
        (readable(&out.text, &sites), sites)
    }

    #[test]
    fn an_arithmetic_operator_becomes_a_switch_of_its_expression() {
        let (text, _) = render_rewrites("fn f(a: u8) -> u8 { a + 1 }");
        assert!(
            text.contains(
                "_ => ({ ((match ID { M2 => (a - 1,), M3 => (a * 1,), _ => (a + 1,) }).0) })"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_return_value_switch_keeps_the_body_a_block() {
        let (text, _) = render_rewrites("fn f(a: u8) -> Option<u8> { Some(a) }");
        assert_eq!(
            text,
            "fn f(a: u8) -> Option<u8> { (match ID { M0 => ({ None }), M1 => ({ Some(0) }), \
             M2 => ({ Some(1) }), _ => ({ Some(a) }) }) }"
        );
    }

    #[test]
    fn a_deleted_arm_gets_a_guard_and_keeps_its_own_guard() {
        let (text, _) =
            render_rewrites("fn f(a: u8) -> u8 { match a { 1 => 2, x if x > 3 => 4, _ => 5 } }");
        assert!(text.contains("1 if ID != M"), "{text}");
        assert!(text.contains(" => 2,"), "{text}");
        // The guard of the second arm keeps its own switch of the match guard.
        assert!(text.contains("x if ID != M"), "{text}");
        assert!(text.contains(" && ((match ID { M"), "{text}");
        assert!(text.contains("_ => (x > 3) })) => 4"), "{text}");
    }

    #[test]
    fn a_unary_operator_switch_holds_the_operand() {
        let (text, _) = render_rewrites("fn f(a: i8) -> i8 { -a }");
        assert!(
            text.contains("((match ID { M3 => (a,), _ => (-a,) }).0)"),
            "{text}"
        );
    }

    #[test]
    fn a_switch_borrows_operands_with_a_temporary_value_first() {
        let source = "fn f(a: A) { g(a.b() // left\n < (a.c() == a.d())); }\n";
        let (out, sites) = render_all(source);
        assert_eq!(
            readable(&out.text, &sites),
            "fn f(a: A) { g((match (&(a.b()), \n&(((match (&(a.c()), &(a.d()), ) \
             { (__fallow_left, __fallow_right) => match ID { \
             M2 => (*__fallow_left != *__fallow_right), \
             _ => (*__fallow_left == *__fallow_right) } }))), ) \
             { (__fallow_left, __fallow_right) => match ID { \
             M0 => (*__fallow_left <= *__fallow_right), \
             M1 => (*__fallow_left >= *__fallow_right), \
             _ => (*__fallow_left < *__fallow_right) } })); }\n"
        );
    }

    #[test]
    fn a_rebuild_mutant_in_a_constant_context_has_no_schema_site() {
        let (_, sites) = render_rewrites("const fn f(a: u8) -> u8 { a + 1 }");
        assert!(sites.is_empty());
    }

    #[test]
    fn one_arm_for_each_replacement() {
        let (out, sites) = render_all("fn f() -> bool { 1 < 2 }");
        assert_eq!(
            readable(&out.text, &sites),
            "fn f() -> bool { (match ID { M0 => (1 <= 2), M1 => (1 >= 2), _ => (1 < 2) }) }"
        );
    }

    #[test]
    fn condition_is_negated_with_parentheses() {
        let (out, sites) = render_all("fn f(a: bool) { if a {} }");
        assert_eq!(
            readable(&out.text, &sites),
            "fn f(a: bool) { if (match ID { M0 => (!(a)), _ => (a) }) {} }"
        );
    }

    #[test]
    fn mutant_arms_hold_the_plain_operands() {
        let (out, sites) = render_all("fn f(a: bool) -> bool { a == a && a != a }");
        assert_eq!(
            readable(&out.text, &sites),
            "fn f(a: bool) -> bool { (match ID { M0 => (a == a || a != a), _ => (\
             (match ID { M1 => (a != a), _ => (a == a) }) && \
             (match ID { M2 => (a == a), _ => (a != a) })) }) }"
        );
    }

    #[test]
    fn deep_chain_grows_with_depth_and_not_exponentially() {
        let chain = vec!["a"; 64].join(" && ");
        let source = format!("fn f(a: bool) -> bool {{ {chain} }}");
        let (out, _) = render_all(&source);
        assert!(out.text.len() < source.len() * 100, "{}", out.text.len());
    }

    #[test]
    fn replacement_lt_gets_parentheses_around_a_cast() {
        let (out, sites) = render_all("fn f(a: u8, b: usize) -> bool { a as usize >= b }");
        assert!(
            readable(&out.text, &sites).contains("M1 => ((a as usize) < b),"),
            "{}",
            out.text
        );
    }

    #[test]
    fn replacement_has_spaces_so_tokens_do_not_join() {
        let (out, sites) = render_all("fn f(a: i8) -> bool { a>=-1 }");
        assert!(
            readable(&out.text, &sites).contains("M1 => ((a) < -1),"),
            "{}",
            out.text
        );
    }

    #[test]
    fn block_like_operand_stays_an_operand() {
        let (out, sites) = render_all("fn f(a: u8) { let _ = unsafe { a } == 1; }");
        assert_eq!(
            readable(&out.text, &sites),
            "fn f(a: u8) { let _ = (match ID { M0 => (unsafe { a } != 1), _ => (unsafe { a } == 1) }); }"
        );
    }

    #[test]
    fn probe_arm_holds_a_name_with_the_id() {
        let source = "fn f() -> bool { 1 == 2 }";
        let found = parse(source);
        let id = found.sites[0].mutants[0].id;
        let out = render(
            source,
            &found.sites,
            &all_ids(&found.sites),
            false,
            Mode::Probe,
            Edition::Edition2021,
        );
        assert!(
            out.text.contains(&format!("{PROBE_PREFIX}{id:x}")),
            "{}",
            out.text
        );
        assert!(out.text.contains("_ => (1 == 2)"), "{}", out.text);
    }

    #[test]
    fn disabled_site_stays_plain_text() {
        let source = "fn f() -> bool { 1 == 2 }";
        let found = parse(source);
        let out = render(
            source,
            &found.sites,
            &BTreeSet::new(),
            false,
            Mode::Schema,
            Edition::Edition2021,
        );
        assert_eq!(out.text, source);
        assert!(out.regions.is_empty());
    }

    #[test]
    fn disabled_outer_site_keeps_the_inner_switch() {
        let source = "fn f(a: bool) -> bool { a == a && a }";
        let found = parse(source);
        let inner: BTreeSet<u64> = [found.sites[1].mutants[0].id].into();
        let out = render(
            source,
            &found.sites,
            &inner,
            false,
            Mode::Schema,
            Edition::Edition2021,
        );
        assert_eq!(
            readable(&out.text, &found.sites),
            "fn f(a: bool) -> bool { (match ID { M1 => (a != a), _ => (a == a) }) && a }"
        );
    }

    #[test]
    fn single_line_site_keeps_the_line_count() {
        let source = "fn f() -> bool {\n    1 == 2\n}\n";
        let (out, _) = render_all(source);
        assert_eq!(out.text.lines().count(), source.lines().count());
    }

    #[test]
    fn crate_root_keeps_its_first_lines_and_gets_the_helper_at_the_end() {
        let source = "#!/usr/bin/env tool\n#![forbid(unused_parens)]\nfn f() -> bool { 1 == 2 }";
        let found = parse(source);
        let out = render(
            source,
            &found.sites,
            &all_ids(&found.sites),
            true,
            Mode::Schema,
            Edition::Edition2021,
        );
        assert!(
            out.text
                .starts_with("#!/usr/bin/env tool\n#![forbid(unused_parens)]\nfn f()"),
            "{}",
            out.text
        );
        assert!(out.text.contains("mod __fallow_schema"));
        assert!(out.text.contains("extern crate std as fallow_std;"));
    }

    /// Unix only: Windows gives the mutant in an environment variable, not in a record.
    #[cfg(unix)]
    #[test]
    fn the_record_has_the_size_that_the_helper_reads() {
        let record = mutant_record(0xfa);
        assert_eq!(record, "fallow-mutant:00000000000000fa");
        assert!(HELPER.contains(&format!("const SIZE: usize = {};", record.len())));
        assert!(HELPER.contains(&format!("b\"{RECORD_PREFIX}\"")));
        assert!(HELPER.contains(&format!("\"/dev/fd/{MUTANT_FD}\"")));
    }

    #[test]
    fn owner_of_finds_the_innermost_part() {
        let source = "fn f(a: bool) -> bool { a == a && a }";
        let (out, sites) = render_all(source);
        let (outer, inner) = (&sites[0], &sites[1]);
        let find = |needle: &str| {
            let Some(start) = out.text.find(needle) else {
                panic!("{needle} is not in {}", out.text);
            };
            start..start + needle.len()
        };
        assert_eq!(
            out.owner_of(find("a == a || a")),
            Some(Owner::Arm(outer.mutants[0].id))
        );
        assert_eq!(
            out.owner_of(find("a != a")),
            Some(Owner::Arm(inner.mutants[0].id))
        );
        assert_eq!(out.owner_of(find("&& a)")), Some(Owner::Site(0)));
        let inner_call = {
            let needle = "crate::__fallow_schema::active()";
            let Some(first) = out.text.find(needle) else {
                panic!("no switch");
            };
            let start = first + needle.len();
            let Some(second) = out.text[start..].find(needle) else {
                panic!("no inner switch");
            };
            start + second..start + second + needle.len()
        };
        assert_eq!(out.owner_of(inner_call), Some(Owner::Site(1)));
        assert_eq!(out.owner_of(find("fn f")), None);
        assert_eq!(out.owner_of(0..out.text.len()), None);
    }

    #[test]
    fn crlf_text_stays_in_place_around_the_splice() {
        let source = "fn f() -> bool {\r\n    1 == 2\r\n}\r\n";
        let (out, sites) = render_all(source);
        assert_eq!(
            readable(&out.text, &sites),
            "fn f() -> bool {\r\n    (match ID { M0 => (1 != 2), _ => (1 == 2) })\r\n}\r\n"
        );
    }

    #[test]
    fn comparison_mutated_text_keeps_line_breaks_between_operands() {
        let source = "pub fn line(x: u8) -> u32 {\n    let a = (x.count_ones()\n        == 1, 0); if a.0 { 0 } else { line!() }\n}\n";
        let found = parse(source);
        let site = &found.sites[0];
        let text = mutated_text(source, site, &site.mutants[0]);
        assert_eq!(text, "x.count_ones()\n        != 1");
    }

    #[test]
    fn multiline_switch_keeps_line_numbers_for_code_below() {
        let source =
            "pub fn f(x: u32) -> (bool,) {\n    let y = x +\n        1;\n    (y > line!(),)\n}\n";
        let (text, _) = render_rewrites(source);
        assert_eq!(
            text.matches('\n').count(),
            source.matches('\n').count(),
            "{text}"
        );
        let line_of = |s: &str| {
            let pos = s.find("line!()").unwrap_or(0);
            s[..pos].matches('\n').count() + 1
        };
        assert_eq!(line_of(&text), line_of(source), "{text}");
    }

    #[test]
    fn multiline_switch_inside_comparison_keeps_line_number_and_strips_comments() {
        let source = "pub fn f(x: u32) -> (bool,) {\n    (x // left\n        + 1 > line!(),)\n}\n";
        let mut found = parse(source);
        let Ok(rewrites) =
            crate::mutation::rewrites::find_rewrites(source, Edition::Edition2021, "src/lib.rs")
        else {
            panic!("the source parses");
        };
        found
            .sites
            .extend(crate::mutation::rewrites::schema_sites(&rewrites.rewrites));
        found.sites.sort_by_key(|site| {
            (
                site.range.start,
                std::cmp::Reverse(site.range.end),
                site.origin.is_none(),
            )
        });
        let enabled = all_ids(&found.sites);
        let out = render(
            source,
            &found.sites,
            &enabled,
            false,
            Mode::Schema,
            Edition::Edition2021,
        );
        assert_eq!(
            out.text.matches('\n').count(),
            source.matches('\n').count(),
            "{}",
            out.text
        );
        let line_of = |s: &str| {
            let pos = s.find("line!()").unwrap_or(0);
            s[..pos].matches('\n').count() + 1
        };
        assert_eq!(line_of(&out.text), line_of(source), "{}", out.text);
        assert!(
            crate::parse::with_parsed(&out.text, Edition::Edition2021, |_, _| ()).is_ok(),
            "rendered schema must parse:\n{}",
            out.text
        );
    }

    #[test]
    fn multiline_raw_string_in_condition_keeps_line_count() {
        let source = "pub fn f(s: &str) -> u32 {\n    if s.contains(r\"a\nb\") {\n        return 0;\n    }\n    line!()\n}\n";
        let (out, _) = render_all(source);
        assert_eq!(
            out.text.matches('\n').count(),
            source.matches('\n').count(),
            "{}",
            out.text
        );
        assert!(
            crate::parse::with_parsed(&out.text, Edition::Edition2021, |_, _| ()).is_ok(),
            "rendered schema must parse:\n{}",
            out.text
        );
    }

    #[test]
    fn flatten_arm_uses_file_edition_and_refuses_line_doc_comments() {
        assert_eq!(
            flatten_arm("p!(#\"/*x*/\")\n    + 1", Edition::Edition2021).as_deref(),
            Some("p!(#\"/*x*/\") + 1")
        );
        assert_eq!(
            flatten_arm(
                "{\n    /// doc\n    struct S;\n    a\n} + 1",
                Edition::Edition2021
            ),
            None
        );
        assert_eq!(
            flatten_arm("{\n    //! inner\n    a\n} + 1", Edition::Edition2021),
            None
        );
    }

    #[test]
    fn deleted_arm_guard_keeps_line_break_between_pattern_and_if() {
        let source = "fn f(a: u8) -> u8 {\n    match a {\n        x\n            if x > 3 => 4,\n        _ => 5,\n    }\n}\n";
        let (text, _) = render_rewrites(source);
        assert_eq!(
            text.matches('\n').count(),
            source.matches('\n').count(),
            "{text}"
        );
    }
}
