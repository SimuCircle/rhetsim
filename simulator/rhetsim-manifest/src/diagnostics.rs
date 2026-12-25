//! Source locations for manifest parse and semantic diagnostics.
//!
//! Manifest validation runs on typed values where serde's source spans are
//! already gone. The loader keeps the original layer texts in a
//! [`SourceIndex`] and uses it to prefix errors with `file:line:` by matching
//! the identifiers and fields mentioned in each diagnostic against the
//! declarations in the source text. Parse errors that already carry a line
//! (TOML / JSON deserializers) are prefixed without re-parsing.

use rhetsim_core::error::RhetError;

/// Original source text of one manifest/layer file.
#[derive(Debug, Clone)]
struct SourceFile {
    path: String,
    lines: Vec<String>,
}

/// Index of source texts used to attach file/line information to diagnostics.
#[derive(Debug, Clone, Default)]
pub(crate) struct SourceIndex {
    files: Vec<SourceFile>,
}

impl SourceIndex {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push(&mut self, path: impl Into<String>, text: &str) {
        self.files.push(SourceFile {
            path: path.into(),
            lines: text.lines().map(str::to_string).collect(),
        });
    }

    /// Prefix an error message with `file:line:` when a location is available.
    pub(crate) fn annotate_message(&self, message: &str) -> String {
        let Some(first) = self.files.first() else {
            return message.to_string();
        };
        if has_leading_location(message) {
            return message.to_string();
        }
        if let Some(line) = parse_error_line(message) {
            return format!("{}:{line}: {message}", first.path);
        }
        if let Some((path, line)) = self.locate(message) {
            return format!("{path}:{line}: {message}");
        }
        format!("{}:1: {message}", first.path)
    }

    pub(crate) fn annotate_report(
        &self,
        report: &mut crate::pipeline::validator::ValidationReport,
    ) {
        for error in &mut report.errors {
            *error = self.annotate_message(error);
        }
    }

    pub(crate) fn annotate_error(&self, error: RhetError) -> RhetError {
        match error {
            RhetError::InvalidConfig(message) => {
                RhetError::InvalidConfig(self.annotate_message(&message))
            }
            RhetError::RealizeFailed(message) => {
                RhetError::RealizeFailed(self.annotate_message(&message))
            }
            other => other,
        }
    }

    fn locate(&self, message: &str) -> Option<(String, usize)> {
        // Sources are ordered from base to derived layer. Duplicate or
        // conflicting identifiers may appear in more than one layer (for
        // example the same slot declared in both SoC and board), so prefer
        // the later declaring layer; single-file duplicates still resolve to
        // their second occurrence inside `locate_in_lines`.
        for file in self.files.iter().rev() {
            if let Some(line) = locate_in_lines(&file.lines, message) {
                return Some((file.path.clone(), line));
            }
        }
        None
    }
}

/// Format a deserializer error with its context path and extracted line.
pub(crate) fn format_parse_error(context: &str, message: &str) -> String {
    if has_leading_location(message) {
        return message.to_string();
    }
    match parse_error_line(message) {
        Some(line) => format!("{context}:{line}: {message}"),
        None => format!("{context}: {message}"),
    }
}

fn parse_error_line(message: &str) -> Option<usize> {
    let mut rest = message;
    while let Some(index) = rest.find("at line ") {
        let after = &rest[index + "at line ".len()..];
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(line) = digits.parse::<usize>() {
            return Some(line);
        }
        rest = after;
    }
    None
}

fn has_leading_location(message: &str) -> bool {
    let Some(colon) = message.find(':') else {
        return false;
    };
    let rest = &message[colon + 1..];
    let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    digits > 0 && rest[digits..].starts_with(": ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclKind {
    Unit,
    Template,
    Bus,
    Domain,
    Boundary,
    Slot,
    SlotTemplate,
    Other,
}

#[derive(Debug, Clone)]
struct Decl {
    kind: DeclKind,
    id: String,
    line: usize,
}

#[derive(Debug, Clone)]
struct Assignment {
    key: String,
    line: usize,
}

#[derive(Debug, Default)]
struct FileIndex {
    decls: Vec<Decl>,
    assignments: Vec<Assignment>,
    occurrences: Vec<(String, usize)>,
    headers: Vec<(String, usize)>,
}

fn build_index(lines: &[String]) -> FileIndex {
    let mut index = FileIndex::default();
    let mut section = DeclKind::Other;
    for (offset, raw) in lines.iter().enumerate() {
        let line_no = offset + 1;
        let code = strip_comment(raw);
        let trimmed = code.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let header = trimmed
                .trim_matches(|c| c == '[' || c == ']')
                .trim()
                .to_string();
            if !header.is_empty() {
                section = header_kind(&header);
                index.headers.push((header, line_no));
            }
            continue;
        }
        let quoted = quoted_literals(trimmed);
        for value in &quoted {
            index.occurrences.push((value.clone(), line_no));
        }
        if let Some(key) = assignment_key(trimmed) {
            if key == "id" {
                if let Some(id) = quoted.first() {
                    index.decls.push(Decl {
                        kind: section,
                        id: id.clone(),
                        line: line_no,
                    });
                }
            }
            index.assignments.push(Assignment { key, line: line_no });
        }
    }
    index
}

fn header_kind(header: &str) -> DeclKind {
    match header.rsplit('.').next().unwrap_or(header) {
        "units" => DeclKind::Unit,
        "templates" => DeclKind::Template,
        "buses" => DeclKind::Bus,
        "domains" => DeclKind::Domain,
        "boundaries" => DeclKind::Boundary,
        "slots" => DeclKind::Slot,
        "slot_templates" => DeclKind::SlotTemplate,
        _ => DeclKind::Other,
    }
}

fn strip_comment(line: &str) -> String {
    let mut out = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in line.chars() {
        if let Some(active) = quote {
            out.push(ch);
            if active == '"' && escaped {
                escaped = false;
                continue;
            }
            if active == '"' && ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == active {
                quote = None;
            }
            continue;
        }
        if ch == '#' {
            break;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
        }
        out.push(ch);
    }
    out
}

fn quoted_literals(text: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '"' && ch != '\'' {
            continue;
        }
        let quote = ch;
        let mut value = String::new();
        while let Some(inner) = chars.next() {
            if inner == quote {
                values.push(value);
                break;
            }
            if quote == '"' && inner == '\\' {
                match chars.next() {
                    Some('n') => value.push('\n'),
                    Some('t') => value.push('\t'),
                    Some(other) => value.push(other),
                    None => break,
                }
            } else {
                value.push(inner);
            }
        }
    }
    values
}

fn assignment_key(line: &str) -> Option<String> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if let Some(active) = quote {
            if active == '"' && escaped {
                escaped = false;
                continue;
            }
            if active == '"' && ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == active {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '=' | ':' => {
                let key = line[..idx].trim().trim_matches('"').trim().to_string();
                if !key.is_empty() && !key.contains(char::is_whitespace) {
                    return Some(key);
                }
                return None;
            }
            _ => {}
        }
    }
    None
}

fn message_tokens(message: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut rest = message;
    while let Some(start) = rest.find('\'') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('\'') else {
            break;
        };
        tokens.push(after[..end].to_string());
        rest = &after[end + 1..];
    }
    tokens
}

fn decl_lines(index: &FileIndex, kind: DeclKind, token: &str) -> Vec<usize> {
    let mut lines: Vec<usize> = index
        .decls
        .iter()
        .filter(|decl| decl_matches(decl, kind, token))
        .map(|decl| decl.line)
        .collect();
    if lines.is_empty() {
        lines = index
            .decls
            .iter()
            .filter(|decl| id_matches(&decl.id, token))
            .map(|decl| decl.line)
            .collect();
    }
    lines.dedup();
    lines
}

fn decl_matches(decl: &Decl, kind: DeclKind, token: &str) -> bool {
    let kind_matches =
        decl.kind == kind || (decl.kind == DeclKind::Other && kind != DeclKind::Other);
    kind_matches && id_matches(&decl.id, token)
}

fn id_matches(decl_id: &str, token: &str) -> bool {
    if decl_id == token {
        return true;
    }
    token.rsplit('.').next().is_some_and(|leaf| leaf == decl_id)
}

fn literal_line(index: &FileIndex, token: &str, occurrence: usize) -> Option<usize> {
    let lines: Vec<usize> = index
        .occurrences
        .iter()
        .filter(|(value, _)| value == token)
        .map(|(_, line)| *line)
        .collect();
    lines.get(occurrence).or_else(|| lines.first()).copied()
}

fn declare_duplicate_line(index: &FileIndex, kinds: &[DeclKind], token: &str) -> Option<usize> {
    for kind in kinds {
        let lines = decl_lines(index, *kind, token);
        if lines.len() > 1 {
            return Some(lines[1]);
        }
        if let Some(line) = lines.first() {
            return Some(*line);
        }
    }
    literal_line(index, token, 1)
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    if needle.len() < 3 {
        return false;
    }
    haystack.match_indices(needle).any(|(start, _)| {
        let before = haystack[..start].chars().next_back();
        let after = haystack[start + needle.len()..].chars().next();
        let boundary = |ch: Option<char>| ch.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
        boundary(before) && boundary(after)
    })
}

fn locate_in_lines(lines: &[String], message: &str) -> Option<usize> {
    let index = build_index(lines);
    let tokens = message_tokens(message);
    let lower = message.to_ascii_lowercase();

    if lower.contains("unknown unit kind") {
        if let Some(token) = tokens.last() {
            let kind = if lower.contains("for template") {
                &[DeclKind::Template, DeclKind::SlotTemplate][..]
            } else {
                &[DeclKind::Unit][..]
            };
            if let Some(line) = declare_duplicate_line(&index, kind, token) {
                return Some(line);
            }
            if let Some(line) = literal_line(&index, token, 0) {
                return Some(line);
            }
            if let Some(kind_token) = tokens.first() {
                if let Some(line) = literal_line(&index, kind_token, 0) {
                    return Some(line);
                }
            }
        }
    }

    if lower.contains("duplicate ") || lower.contains("declared more than once") {
        let kinds: &[DeclKind] = if lower.contains("slot template") {
            &[DeclKind::SlotTemplate, DeclKind::Template]
        } else if lower.contains("template") {
            &[DeclKind::Template, DeclKind::SlotTemplate]
        } else if lower.contains("sub-unit") || lower.contains("unit id") {
            &[DeclKind::Unit]
        } else if lower.contains("bus id") {
            &[DeclKind::Bus]
        } else if lower.contains("slot id") {
            &[DeclKind::Slot]
        } else if lower.contains("domain") {
            &[DeclKind::Domain]
        } else if lower.contains("boundary") {
            &[DeclKind::Boundary]
        } else {
            &[]
        };
        if let Some(token) = tokens.last() {
            if let Some(line) = declare_duplicate_line(&index, kinds, token) {
                return Some(line);
            }
        }
        if let Some(line) = tokens
            .last()
            .and_then(|token| literal_line(&index, token, 1))
        {
            return Some(line);
        }
    }

    if lower.contains("slot template '") {
        if let Some(token) = tokens.first() {
            if let Some(line) =
                declare_duplicate_line(&index, &[DeclKind::SlotTemplate, DeclKind::Template], token)
            {
                return Some(line);
            }
        }
    }

    if lower.contains("unknown ") {
        if let Some(token) = tokens.last() {
            if let Some(line) = literal_line(&index, token, 0) {
                return Some(line);
            }
            let lines = decl_lines(&index, DeclKind::Other, token);
            if let Some(line) = lines.first() {
                return Some(*line);
            }
        }
    }

    for (marker, kinds) in [
        ("domain '", &[DeclKind::Domain][..]),
        ("boundary '", &[DeclKind::Boundary][..]),
        ("bus '", &[DeclKind::Bus][..]),
        ("slot '", &[DeclKind::Slot][..]),
        ("unit '", &[DeclKind::Unit][..]),
    ] {
        if lower.contains(marker) {
            if let Some(token) = tokens.first() {
                if let Some(line) = declare_duplicate_line(&index, kinds, token) {
                    return Some(line);
                }
                if let Some(line) = literal_line(&index, token, 0) {
                    return Some(line);
                }
            }
        }
    }

    for token in tokens.iter().rev() {
        let lines = decl_lines(&index, DeclKind::Other, token);
        if let Some(line) = lines.first() {
            return Some(*line);
        }
        if let Some(line) = literal_line(&index, token, 0) {
            return Some(line);
        }
    }

    if tokens.is_empty() {
        for assignment in &index.assignments {
            if contains_word(&lower, &assignment.key.to_ascii_lowercase()) {
                return Some(assignment.line);
            }
        }
        for (header, line) in &index.headers {
            if let Some(leaf) = header.rsplit('.').next() {
                if contains_word(&lower, &leaf.to_ascii_lowercase()) {
                    return Some(*line);
                }
            }
        }
    }
    None
}
