//! dpkg-gencontrol-compatible binary control file generator.
//!
//! Reads `debian/control` (source stanza + one binary stanza), resolves
//! `${...}` substitution variables, evaluates arch/profile restrictions
//! against the host build, computes `Installed-Size`, and emits a
//! `DEBIAN/control`-format file with canonical field ordering — matching
//! the semantics of Debian's `dpkg-gencontrol` (dpkg-dev).

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// deb822 control parsing
// ---------------------------------------------------------------------------

/// One deb822 stanza: ordered (name, value) pairs. Values keep embedded
/// newlines for continuation lines (`Field: first\n second`).
#[derive(Debug, Clone, Default)]
pub struct Stanza {
    pub fields: Vec<(String, String)>,
}

impl Stanza {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn set(&mut self, name: &str, value: &str) {
        for (k, v) in &mut self.fields {
            if k.eq_ignore_ascii_case(name) {
                *v = value.to_string();
                return;
            }
        }
        self.fields.push((name.to_string(), value.to_string()));
    }

    pub fn remove(&mut self, name: &str) {
        self.fields.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
    }

    pub fn names(&self) -> Vec<&str> {
        self.fields.iter().map(|(k, _)| k.as_str()).collect()
    }
}

/// Parse a deb822 control document into stanzas (paragraphs separated by
/// blank lines; `Key: value` fields with space/tab continuation lines).
pub fn parse_control(text: &str) -> Result<Vec<Stanza>, String> {
    let mut stanzas = Vec::new();
    let mut cur = Stanza::default();
    let mut last_key: Option<usize> = None;

    for line in text.lines() {
        if line.trim().is_empty() {
            if !cur.fields.is_empty() {
                stanzas.push(std::mem::take(&mut cur));
            }
            last_key = None;
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            // Continuation line
            let idx = match last_key {
                Some(i) => i,
                None => return Err("continuation line without field".into()),
            };
            cur.fields[idx].1.push('\n');
            cur.fields[idx].1.push_str(line);
            continue;
        }
        let (key, value) = match line.split_once(':') {
            Some((k, v)) => (
                k.trim().to_string(),
                v.strip_prefix(' ').unwrap_or(v).to_string(),
            ),
            None => return Err(format!("bad line in control file: {line:?}")),
        };
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(format!("bad field name {key:?}"));
        }
        cur.fields.push((key, value));
        last_key = Some(cur.fields.len() - 1);
    }
    if !cur.fields.is_empty() {
        stanzas.push(cur);
    }
    Ok(stanzas)
}

// ---------------------------------------------------------------------------
// Debian changelog (first entry) parsing
// ---------------------------------------------------------------------------

/// First-entry info extracted from a Debian changelog.
#[derive(Debug, Clone, Default)]
pub struct ChangelogEntry {
    pub name: String,
    pub version: String,
    /// `Binary-Only` field present in the entry header.
    pub binary_only: bool,
    /// Raw header field pairs (`key=value`) for field transfer.
    pub header_fields: Vec<(String, String)>,
}

/// Parse the first changelog entry header:
/// `name (version) suite; urgency=...` plus `key=value` trailer fields.
pub fn parse_changelog_entry(text: &str) -> Option<ChangelogEntry> {
    let mut lines = text.lines();
    let header = lines.next()?.trim();
    if header.starts_with("#") || header.is_empty() {
        return None;
    }
    // name (version) rest...
    let open = header.find('(')?;
    let close = header[open..].find(')')? + open;
    let name = header[..open].trim().to_string();
    let version = header[open + 1..close].trim().to_string();
    let mut e = ChangelogEntry {
        name,
        version,
        ..Default::default()
    };
    // Header fields after ';' are urgency=... style; scan whole entry for
    // `Binary-Only:` style fields? Real changelog format uses `Binary-Only: yes`
    // lines within the entry header block. Scan until first blank line.
    for line in lines {
        let t = line.trim_end();
        if t.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = t.split_once(':') {
            let k = k.trim().to_string();
            if k.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                if k.eq_ignore_ascii_case("binary-only") {
                    e.binary_only = true;
                }
                e.header_fields.push((k, v.trim().to_string()));
            }
        }
    }
    Some(e)
}

/// Extract `(name, version)` of the *next* changelog entry — used when the
/// first entry carries `Binary-Only` (binNMU source version comes from the
/// previous changelog entry).
pub fn changelog_entry_version_at(text: &str, skip_first: bool) -> Option<(String, String)> {
    let mut entries = Vec::new();
    let mut cur_start = true;
    let mut pending: Option<String> = None;
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        // Entry header heuristic: `name (ver)` at column 0.
        if !line.starts_with(' ') && !line.starts_with('\t') && line.contains('(') {
            if let Some(h) = pending.take() {
                entries.push(h);
            }
            pending = Some(line.to_string());
            cur_start = true;
            continue;
        }
        let _ = cur_start;
    }
    if let Some(h) = pending {
        entries.push(h);
    }
    let idx = if skip_first { 1 } else { 0 };
    let h = entries.get(idx)?;
    let open = h.find('(')?;
    let close = h[open..].find(')')? + open;
    Some((
        h[..open].trim().to_string(),
        h[open + 1..close].trim().to_string(),
    ))
}

// ---------------------------------------------------------------------------
// Substitution variables
// ---------------------------------------------------------------------------

const ATTR_USED: u8 = 1;
const ATTR_AUTO: u8 = 2;
const ATTR_OPT: u8 = 4;
const ATTR_DEEP: u8 = 8;
const ATTR_AGED: u8 = 16;
const MAX_SUBSTS: usize = 50;

/// Find the next `${name}` reference; returns (start, end_inclusive, name).
/// Names match `[-:0-9a-zA-Z_]+` per the real regex.
fn next_var_ref(s: &str) -> Option<(usize, usize, String)> {
    let start = s.find("${")?;
    let end_rel = s[start + 2..].find('}')?;
    let end = start + 2 + end_rel;
    let vn = &s[start + 2..end];
    if vn.is_empty()
        || !vn
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == ':' || c == '_')
    {
        return None;
    }
    Some((start, end, vn.to_string()))
}

/// ${var} substitution store, mirroring Dpkg::Substvars.
#[derive(Debug, Default)]
pub struct Substvars {
    vars: HashMap<String, (String, u8)>,
    /// Insertion order for deterministic unused-warnings (sorted anyway).
    pub msg_prefix: String,
}

impl Substvars {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, key: &str, value: &str, attr: u8) {
        let mut attr = attr;
        if !value.is_empty() && value.contains('$') {
            attr |= ATTR_DEEP;
        }
        self.vars.insert(key.to_string(), (value.to_string(), attr));
    }

    pub fn set_as_used(&mut self, key: &str, value: &str) {
        self.set(key, value, ATTR_USED);
    }

    pub fn set_as_auto(&mut self, key: &str, value: &str) {
        self.set(key, value, ATTR_USED | ATTR_AUTO);
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(|(v, _)| v.as_str())
    }

    /// Parse a substvars file: `name=value`, `name?=value` (optional),
    /// `#` comments. Returns count of parsed entries.
    pub fn parse(&mut self, text: &str, desc: &str) -> Result<usize, String> {
        let mut count = 0;
        for (n, raw) in text.lines().enumerate() {
            let line = raw.strip_suffix('\n').unwrap_or(raw);
            let t = line.trim_end_matches('\r');
            if t.trim_start().starts_with('#') || t.trim().is_empty() {
                continue;
            }
            // name[?]=value ; name = \w[-:0-9A-Za-z]*
            let bytes = t.as_bytes();
            let mut i = 0;
            let name_start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'_'
                    || bytes[i] == b'-'
                    || bytes[i] == b':')
                && !(i == name_start && !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_'))
            {
                i += 1;
            }
            // first char must be \w (alnum/underscore)
            let name = &t[name_start..i];
            if name.is_empty()
                || !(name.chars().next().unwrap().is_ascii_alphanumeric() || name.starts_with('_'))
            {
                return Err(format!(
                    "bad line in substvars file {desc} at line {}",
                    n + 1
                ));
            }
            let mut attr = 0u8;
            let mut j = i;
            if j < bytes.len() && bytes[j] == b'?' {
                attr = ATTR_USED | ATTR_OPT;
                j += 1;
            }
            if j >= bytes.len() || bytes[j] != b'=' {
                return Err(format!(
                    "bad line in substvars file {desc} at line {}",
                    n + 1
                ));
            }
            let value = &t[j + 1..];
            self.set(name, value, attr);
            count += 1;
        }
        Ok(count)
    }

    pub fn load_file(&mut self, path: &Path) -> Result<usize, String> {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("cannot read substvars file {}: {e}", path.display()))?;
        self.parse(&text, &path.display().to_string())
    }

    /// Expand `${var}` occurrences. Unknown vars warn and expand empty.
    /// Returns (expanded, warnings).
    pub fn substvars(&mut self, input: &str) -> (String, Vec<String>) {
        let mut warnings = Vec::new();
        let mut v = input.to_string();
        let mut seen: HashMap<String, usize> = HashMap::new();
        while let Some((start, end, vn)) = next_var_ref(&v) {
            {
                if let Some((val, attr)) = self.vars.get(&vn).cloned() {
                    if attr & ATTR_AGED != 0 {
                        warnings.push(format!("obsolete substitution variable ${{{vn}}}"));
                    }
                    *seen.entry(vn.to_string()).or_insert(0) += 1;
                    if seen[&vn] >= MAX_SUBSTS {
                        warnings.push(format!("too many ${{{vn}}} substitutions (recursive?)"));
                        break;
                    }
                    v.replace_range(start..=end, &val);
                    if attr & ATTR_DEEP != 0 {
                        // value itself contains ${...} — loop rescans whole string
                        continue;
                    }
                    // Non-deep value cannot introduce new refs; but other refs may
                    // remain — continue scanning from scratch is fine (seen map
                    // prevents infinite recursion only for deep vars; a static
                    // non-deep value can't create new ${} so loop terminates).
                } else {
                    warnings.push(format!(
                        "substitution variable ${{{vn}}} used, but is not defined"
                    ));
                    v.replace_range(start..end + 1, "");
                }
            }
        }
        (v, warnings)
    }

    /// Warn about defined-but-unused, non-empty, non-auto vars.
    pub fn warn_unused(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut keys: Vec<_> = self.vars.keys().collect();
        keys.sort();
        for k in keys {
            let (v, attr) = &self.vars[k];
            if attr & ATTR_USED == 0 && !v.is_empty() {
                out.push(format!(
                    "substitution variable ${{{k}}} unused, but is defined"
                ));
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Debian version helpers
// ---------------------------------------------------------------------------

/// `source:Upstream-Version` — version with debian revision removed
/// (split at last '-') and epoch retained.
pub fn upstream_version(version: &str) -> String {
    // Strip +bN binNMU suffix handled by caller for source version.
    let (epoch, rest) = match version.split_once(':') {
        Some((e, r)) => (format!("{e}:"), r),
        None => (String::new(), version),
    };
    match rest.rfind('-') {
        Some(i) => format!("{epoch}{}", &rest[..i]),
        None => format!("{epoch}{rest}"),
    }
}

/// Strip `+b<N>` binNMU suffix from a source version.
pub fn strip_bin_nmu(version: &str) -> String {
    let bytes = version.as_bytes();
    if version.len() > 3 && version.ends_with(|c: char| c.is_ascii_digit()) {
        if let Some(bpos) = version.rfind("+b") {
            let suffix = &version[bpos + 2..];
            if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) {
                return version[..bpos].to_string();
            }
        }
        let _ = bytes;
    }
    version.to_string()
}

// ---------------------------------------------------------------------------
// Host architecture
// ---------------------------------------------------------------------------

/// Detect the host Debian architecture (dpkg --print-architecture with
/// uname fallback).
pub fn host_arch() -> String {
    for cmd in [
        &["dpkg", "--print-architecture"][..],
        &["dpkg-architecture", "-qDEB_HOST_ARCH"][..],
    ] {
        if let Ok(out) = std::process::Command::new(cmd[0]).args(&cmd[1..]).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return s;
                }
            }
        }
    }
    // uname fallback
    let machine = std::process::Command::new("uname")
        .arg("-m")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    match machine.as_str() {
        "x86_64" => "amd64".into(),
        "aarch64" => "arm64".into(),
        "armv7l" => "armhf".into(),
        "i686" | "i386" => "i386".into(),
        "ppc64le" => "ppc64el".into(),
        "riscv64" => "riscv64".into(),
        "s390x" => "s390x".into(),
        _ => machine,
    }
}

// ---------------------------------------------------------------------------
// Architecture wildcard matching (dpkg-architecture -i semantics)
// ---------------------------------------------------------------------------

/// Does arch spec `spec` match Debian arch `arch`? Supports the real
/// dpkg-architecture wildcard forms: `any`, `<os>-any`, `any-<arch>`,
/// `<os>-<arch>`, and exact names. Bare `*`/`?` globs are NOT supported
/// (verified against real dpkg-architecture).
pub fn arch_spec_matches(spec: &str, arch: &str) -> bool {
    if spec == arch || spec == "any" {
        return true;
    }
    let (spec_os, spec_arch) = split_os_arch(spec);
    let (arch_os, arch_name) = split_os_arch(arch);
    match (spec_os, spec_arch, arch_os, arch_name) {
        (Some(so), Some(sa), Some(ao), Some(aa)) => so == ao && (sa == "any" || sa == aa),
        (Some(so), None, Some(ao), Some(_)) => so == ao && spec == arch,
        (None, Some(sa), Some(_), Some(aa)) => sa == "any" || sa == aa,
        _ => false,
    }
}

/// Split `os-arch` / `arch` / `os-any` forms. Debian arch names use
/// `-` only between os and arch parts; arch names themselves use `-`
/// (e.g. `linux-any`, `kfreebsd-amd64`). Heuristic: last `-` segment that
/// looks like an arch token. Simplified: treat whole string as arch name
/// unless it contains `-any` suffix pattern.
fn split_os_arch(s: &str) -> (Option<&str>, Option<&str>) {
    if let Some(rest) = s.strip_suffix("-any") {
        // `<os>-any` or `any-any`
        if rest == "any" {
            return (Some("any"), Some("any"));
        }
        // os may itself contain dashes (e.g. kfreebsd) — os is everything
        // before last '-' ... but `rest` IS the os part already.
        return (Some(rest), Some("any"));
    }
    if let Some(rest) = s.strip_prefix("any-") {
        return (Some("any"), Some(rest));
    }
    // `<os>-<arch>`: os is known Debian os families; arch is trailing part.
    // Known os prefixes: linux, kfreebsd, hurd, darwin, freebsd, netbsd,
    // openbsd, aix, solaris, mint.
    for os in [
        "linux", "kfreebsd", "hurd", "darwin", "freebsd", "netbsd", "openbsd", "aix", "solaris",
        "mint",
    ] {
        if let Some(arch) = s.strip_prefix(&format!("{os}-")) {
            return (Some(os), Some(arch));
        }
    }
    (None, Some(s))
}

/// Match a single arch-restriction token (with optional `!` negation)
/// against host arch.
pub fn arch_token_matches(token: &str, host: &str) -> bool {
    if let Some(neg) = token.strip_prefix('!') {
        !arch_spec_matches(neg, host)
    } else {
        arch_spec_matches(token, host)
    }
}

// ---------------------------------------------------------------------------
// Dependency field parsing
// ---------------------------------------------------------------------------

/// A single dependency alternative: `name[:archqual] [(rel ver)] [arches] <profiles>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Dep {
    pub name: String,
    pub archqual: Option<String>,
    pub relation: Option<(String, String)>, // (op, version)
    pub arches: Vec<String>,
    pub restrictions: Vec<Vec<String>>,
}

impl Dep {
    pub fn render(&self) -> String {
        let mut s = self.name.clone();
        if let Some(aq) = &self.archqual {
            s.push(':');
            s.push_str(aq);
        }
        if let Some((rel, ver)) = &self.relation {
            s.push_str(&format!(" ({rel} {ver})"));
        }
        if !self.arches.is_empty() {
            s.push_str(&format!(" [{}]", self.arches.join(" ")));
        }
        for group in &self.restrictions {
            s.push_str(&format!(" <{}>", group.join(" ")));
        }
        s
    }
}

/// A dependency field parsed into AND-groups; each group is a set of
/// `|`-separated alternatives (union fields have one dep per group).
#[derive(Debug, Clone)]
pub struct DepField {
    /// Groups of alternatives: outer = AND (comma), inner = OR (pipe).
    pub groups: Vec<Vec<Dep>>,
    /// Whether this is a union field (Conflicts, Provides, ...).
    pub union: bool,
}

fn split_top_level(s: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for c in s.chars() {
        match c {
            // Only () and [] affect separator depth: version relations
            // contain <<, <=, >=, >> inside parens, and <profile>
            // restrictions never contain , or |.
            '(' | '[' => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' => {
                depth -= 1;
                cur.push(c);
            }
            c if c == sep && depth == 0 => {
                out.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// Parse one dependency atom (no top-level `|` or `,`).
pub fn parse_dep_atom(s: &str) -> Result<Dep, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty dependency".into());
    }
    let mut rest = s;
    // name[:archqual]
    let name_end = rest
        .find(|c: char| c.is_whitespace() || c == '(' || c == '[' || c == '<')
        .unwrap_or(rest.len());
    let namepart = &rest[..name_end];
    let (name, archqual) = match namepart.split_once(':') {
        Some((n, q)) => (n.to_string(), Some(q.to_string())),
        None => (namepart.to_string(), None),
    };
    if name.is_empty() {
        return Err(format!("missing package name in {s:?}"));
    }
    rest = rest[name_end..].trim_start();

    let mut dep = Dep {
        name,
        archqual,
        relation: None,
        arches: Vec::new(),
        restrictions: Vec::new(),
    };

    // Optional (relation version)
    if let Some(stripped) = rest.strip_prefix('(') {
        let close = stripped
            .find(')')
            .ok_or_else(|| format!("unbalanced version in {s:?}"))?;
        let inner = stripped[..close].trim();
        let mut parts = inner.splitn(2, char::is_whitespace);
        let rel = parts.next().unwrap_or("");
        let ver = parts.next().unwrap_or("").trim();
        if !["<<", "<=", "=", ">=", ">>"].contains(&rel) || ver.is_empty() {
            return Err(format!("bad version relation in {s:?}"));
        }
        dep.relation = Some((rel.to_string(), ver.to_string()));
        rest = stripped[close + 1..].trim_start();
    }

    // Optional [arch arch]
    if let Some(stripped) = rest.strip_prefix('[') {
        let close = stripped
            .find(']')
            .ok_or_else(|| format!("unbalanced arch list in {s:?}"))?;
        dep.arches = stripped[..close]
            .split_whitespace()
            .map(|t| t.to_string())
            .collect();
        rest = stripped[close + 1..].trim_start();
    }

    // Optional <profile profile> groups (possibly several)
    while let Some(stripped) = rest.strip_prefix('<') {
        let close = stripped
            .find('>')
            .ok_or_else(|| format!("unbalanced profile restriction in {s:?}"))?;
        dep.restrictions.push(
            stripped[..close]
                .split_whitespace()
                .map(|t| t.to_string())
                .collect(),
        );
        rest = stripped[close + 1..].trim_start();
    }

    if !rest.is_empty() {
        return Err(format!("trailing garbage in dependency {s:?}: {rest:?}"));
    }
    Ok(dep)
}

/// Parse a dependency field value.
/// `union` = comma-separated single deps (Conflicts, Provides, ...);
/// normal = comma-separated AND groups, each with `|` alternatives.
pub fn parse_dep_field(value: &str, union: bool) -> Result<DepField, String> {
    let mut groups = Vec::new();
    for item in split_top_level(value, ',') {
        if union {
            if item.contains('|') {
                return Err("an union dependency can only contain simple dependencies".into());
            }
            groups.push(vec![parse_dep_atom(&item).map_err(|_| item.clone())?]);
        } else {
            let mut alts = Vec::new();
            for alt in split_top_level(&item, '|') {
                alts.push(parse_dep_atom(&alt).map_err(|_| item.clone())?);
            }
            groups.push(alts);
        }
    }
    Ok(DepField { groups, union })
}

/// Evaluate arch/profile qualifiers against host + active profiles.
/// Returns the dep unchanged when it survives, or None when a qualifier
/// evaluates false (dep must be dropped). When `reduce` is false the
/// qualifiers are preserved verbatim (arch:all packages).
pub fn eval_dep_quals(dep: &Dep, host: &str, profiles: &[String], reduce: bool) -> Option<Dep> {
    if !reduce {
        return Some(dep.clone());
    }
    let mut d = dep.clone();
    // Arch list: space-separated alternatives; `!tok` negates.
    if !d.arches.is_empty() {
        let satisfied = d.arches.iter().any(|t| arch_token_matches(t, host));
        if !satisfied {
            return None;
        }
        // Restriction fully determined → strip it (reduce_arch semantics:
        // qualifier removed when it doesn't change the outcome).
        d.arches.clear();
    }
    // Profile restrictions: each <...> group is AND of its tokens;
    // `!name` negates membership in active profiles.
    let mut kept_groups: Vec<Vec<Dep>> = Vec::new();
    for group in &d.restrictions {
        let mut group_ok = true;
        for tok in group {
            let (neg, name) = match tok.strip_prefix('!') {
                Some(n) => (true, n),
                None => (false, tok.as_str()),
            };
            let active = profiles.iter().any(|p| p == name);
            let holds = if neg { !active } else { active };
            if !holds {
                group_ok = false;
                break;
            }
        }
        if !group_ok {
            return None;
        }
        // Group always true → dropped by reduction.
        let _ = &mut kept_groups;
    }
    d.restrictions.clear();
    Some(d)
}

/// Render a parsed dep field back to canonical control syntax.
pub fn render_dep_field(field: &DepField) -> String {
    let mut items = Vec::new();
    for group in &field.groups {
        if field.union {
            // union: one dep per group
            if let Some(d) = group.first() {
                items.push(d.render());
            }
        } else {
            let alts: Vec<String> = group.iter().map(|d| d.render()).collect();
            items.push(alts.join(" | "));
        }
    }
    items.join(", ")
}

// ---------------------------------------------------------------------------
// Canonical field ordering (CTRL_DEB field_ordered_list)
// ---------------------------------------------------------------------------

const FIELD_ORDER: &[&str] = &[
    "Package",
    "Package-Type",
    "Source",
    "Version",
    "Kernel-Version",
    "Built-For-Profiles",
    "Auto-Built-Package",
    "Architecture",
    "Subarchitecture",
    "Installer-Menu-Item",
    "Build-Essential",
    "Essential",
    "Protected",
    "Origin",
    "Bugs",
    "Maintainer",
    "Installed-Size",
    // dep fields (dep_order): Pre-Depends, Depends, Recommends, Suggests,
    // Enhances, Conflicts, Breaks, Replaces, Provides, Built-Using,
    // Static-Built-Using
    "Pre-Depends",
    "Depends",
    "Recommends",
    "Suggests",
    "Enhances",
    "Conflicts",
    "Breaks",
    "Replaces",
    "Provides",
    "Built-Using",
    "Static-Built-Using",
    "Section",
    "Priority",
    "Multi-Arch",
    "Homepage",
    "Description",
    "Tag",
    "Task",
];

/// Fields allowed to transfer into a binary (CTRL_DEB) control stanza —
/// extracted from Dpkg::Control::FieldsCore `allowed & CTRL_DEB`.
const DEB_ALLOWED: &[&str] = &[
    "Architecture",
    "Auto-Built-Package",
    "Breaks",
    "Bugs",
    "Build-Essential",
    "Built-For-Profiles",
    "Built-Using",
    "Conflicts",
    "Depends",
    "Description",
    "Enhances",
    "Essential",
    "Homepage",
    "Installed-Size",
    "Installer-Menu-Item",
    "Kernel-Version",
    "Maintainer",
    "Multi-Arch",
    "Origin",
    "Package",
    "Package-Type",
    "Pre-Depends",
    "Priority",
    "Protected",
    "Provides",
    "Recommends",
    "Replaces",
    "Section",
    "Source",
    "Static-Built-Using",
    "Subarchitecture",
    "Suggests",
    "Tag",
    "Task",
    "Version",
];

/// Dependency fields and their type.
pub fn dep_field_kind(name: &str) -> Option<&'static str> {
    match name {
        "Pre-Depends" | "Depends" | "Recommends" | "Suggests" => Some("normal"),
        "Enhances" | "Conflicts" | "Breaks" | "Replaces" | "Provides" | "Built-Using"
        | "Static-Built-Using" => Some("union"),
        _ => None,
    }
}

/// Transfer a field from a source stanza into the binary output when the
/// field is allowed in CTRL_DEB. Handles `X[SBC]*-` custom-field mapping.
/// Returns the output field name when transferred.
pub fn transfer_field(from: &Stanza, to: &mut Stanza, field: &str) -> Option<String> {
    let canon = capitalize_field(field);
    if DEB_ALLOWED.iter().any(|f| f.eq_ignore_ascii_case(&canon)) {
        if let Some(v) = from.get(&canon) {
            to.set(&canon, v);
            return Some(canon);
        }
        return None;
    }
    // Custom fields: X<dest>-Name where dest letters among S/B/C select
    // the target document. For CTRL_DEB output, names containing 'B' map
    // to the stripped name; 'X-' with empty dest is dropped; S/C-only
    // dests don't apply.
    if let Some(rest) = canon.strip_prefix('X') {
        if let Some(dash) = rest.find('-') {
            let dest = &rest[..dash];
            if dest.to_uppercase().contains('B') {
                let stripped = rest[dash + 1..].to_string();
                if let Some(v) = from.get(&canon) {
                    to.set(&stripped, v);
                    return Some(stripped);
                }
            }
        }
    }
    None
}

/// Capitalize a field name like Dpkg::Control::Fields::field_capitalize:
/// lowercase everything, then ucfirst each dash-separated part
/// (`XB-CUSTOM` -> `Xb-Custom`).
fn capitalize_field(f: &str) -> String {
    f.to_lowercase()
        .split('-')
        .map(|p| {
            let mut c = p.chars();
            match c.next() {
                Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// Render a stanza in canonical CTRL_DEB field order. Fields not in the
/// order list are appended in insertion order.
pub fn render_stanza(stanza: &Stanza) -> String {
    let mut out = String::new();
    let mut used = vec![false; stanza.fields.len()];

    for order_name in FIELD_ORDER {
        for (i, (k, v)) in stanza.fields.iter().enumerate() {
            if used[i] || !k.eq_ignore_ascii_case(order_name) {
                continue;
            }
            used[i] = true;
            write_field(&mut out, k, v);
        }
    }
    for (i, (k, v)) in stanza.fields.iter().enumerate() {
        if !used[i] {
            write_field(&mut out, k, v);
        }
    }
    out
}

fn write_field(out: &mut String, name: &str, value: &str) {
    // Continuation lines already carry their leading space.
    let mut first = true;
    for line in value.split('\n') {
        if first {
            out.push_str(name);
            out.push_str(": ");
            out.push_str(line);
            out.push('\n');
            first = false;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
}

// ---------------------------------------------------------------------------
// Installed-Size computation (dpkg-gencontrol semantics)
// ---------------------------------------------------------------------------

/// Compute installed size in KiB: regular files & symlinks contribute
/// ceil(size/1024) (hardlinks deduped by dev:ino when nlink>1); all other
/// filesystem objects contribute 1 KiB.
#[cfg(unix)]
pub fn compute_installed_size(dir: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let mut size = 0u64;
    let mut seen_hardlinks: HashSet<(u64, u64)> = HashSet::new();
    // File::Find::find() visits the root dir itself (+1 KiB baseline).
    if dir.is_dir() {
        size += 1;
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(md) = fs::symlink_metadata(&p) else {
                continue;
            };
            let ft = md.file_type();
            if ft.is_dir() {
                size += 1;
                stack.push(p);
            } else if ft.is_file() || ft.is_symlink() {
                let key = (md.dev(), md.ino());
                if md.nlink() > 1 {
                    if seen_hardlinks.contains(&key) {
                        continue;
                    }
                    seen_hardlinks.insert(key);
                }
                size += md.len().div_ceil(1024);
            } else {
                size += 1;
            }
        }
    }
    size
}

#[cfg(not(unix))]
pub fn compute_installed_size(dir: &Path) -> u64 {
    let _ = dir;
    0
}

// ---------------------------------------------------------------------------
// Top-level generation
// ---------------------------------------------------------------------------

/// Options mirroring dpkg-gencontrol CLI flags.
#[derive(Debug, Default)]
pub struct GenOptions {
    /// -p: select binary package by name (required when >1 stanza).
    pub package: Option<String>,
    /// -c: control file path (default debian/control).
    pub control_file: PathBuf,
    /// -l: changelog file path (default debian/changelog).
    pub changelog_file: PathBuf,
    /// -v: force binary version.
    pub force_version: Option<String>,
    /// -D field=value overrides.
    pub overrides: Vec<(String, String)>,
    /// -U fields to remove.
    pub removes: Vec<String>,
    /// -V name=value marked-as-used substvars.
    pub substvar_marks: Vec<(String, String)>,
    /// -T substvars files (replace debian/substvars when non-empty).
    pub substvar_files: Vec<PathBuf>,
    /// -P package build dir (default debian/tmp).
    pub build_dir: PathBuf,
    /// -n force filename.
    pub force_filename: Option<String>,
    /// Host arch override (tests).
    pub host_arch: Option<String>,
    /// Active build profiles (DEB_BUILD_PROFILES).
    pub profiles: Vec<String>,
}

impl GenOptions {
    pub fn new() -> Self {
        Self {
            control_file: PathBuf::from("debian/control"),
            changelog_file: PathBuf::from("debian/changelog"),
            build_dir: PathBuf::from("debian/tmp"),
            ..Default::default()
        }
    }
}

/// Fatal generation failure carrying any warnings emitted before the error
/// (mirrors dpkg-gencontrol's warning-then-error output order).
#[derive(Debug)]
pub struct GenFailure {
    pub message: String,
    pub warnings: Vec<String>,
}

impl From<String> for GenFailure {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl From<&str> for GenFailure {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

impl GenFailure {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            warnings: Vec::new(),
        }
    }
}

/// Result of generation.
#[derive(Debug)]
pub struct GenResult {
    /// Rendered control file contents.
    pub control_text: String,
    /// Output filename (deb_<pkg>_<ver>_<arch>.<type> style, epoch-stripped).
    pub filename: String,
    /// Section/Priority for debian/files ("-" when unset).
    pub files_section: String,
    pub files_priority: String,
    /// Whether Auto-Built-Package=yes was set.
    pub auto_built: bool,
    /// Non-fatal warnings (unused substvars, missing Maintainer/Description).
    pub warnings: Vec<String>,
}

/// Generate a binary control file. Mirrors dpkg-gencontrol's pipeline:
/// control+changelog parse → substvars init → field transfer → dep
/// processing → Installed-Size → overrides → substvars → ordered output.
pub fn generate(opts: &GenOptions) -> Result<GenResult, GenFailure> {
    let mut warnings = Vec::new();

    // --- control file ---
    let control_text = fs::read_to_string(&opts.control_file)
        .map_err(|e| format!("cannot read {}: {e}", opts.control_file.display()))?;
    let stanzas = parse_control(&control_text)?;
    if stanzas.is_empty() {
        return Err("no stanzas in control file".into());
    }
    let source = &stanzas[0];
    if source.get("Source").is_none() {
        return Err(GenFailure::new(format!(
            "first stanza of {} lacks a 'Source' field",
            opts.control_file.display()
        )));
    }
    let pkgs: Vec<&Stanza> = stanzas[1..].iter().collect();
    if pkgs.is_empty() {
        return Err("no package stanza found in control info".into());
    }
    if let Some(name) = &opts.package {
        if let Some(err) = pkg_name_is_illegal(name) {
            return Err(GenFailure::new(format!(
                "illegal package name '{name}': {err}"
            )));
        }
    }
    let pkg = if let Some(name) = &opts.package {
        pkgs.iter()
            .find(|s| s.get("Package") == Some(name.as_str()))
            .copied()
            .ok_or_else(|| format!("package {name} not in control info"))?
    } else if pkgs.len() == 1 {
        pkgs[0]
    } else {
        let names: Vec<&str> = pkgs.iter().filter_map(|s| s.get("Package")).collect();
        return Err(GenFailure::new(format!(
            "must specify package since control info has many ({})",
            names.join(" ")
        )));
    };
    if pkg.get("Package").is_none() {
        return Err("stanza lacks the 'Package' field".into());
    }
    if pkg.get("Architecture").is_none() {
        return Err("stanza lacks the 'Architecture' field".into());
    }

    // --- changelog ---
    let changelog_text = fs::read_to_string(&opts.changelog_file)
        .map_err(|e| format!("cannot read {}: {e}", opts.changelog_file.display()))?;
    let entry = parse_changelog_entry(&changelog_text)
        .ok_or_else(|| format!("cannot parse changelog {}", opts.changelog_file.display()))?;

    let mut sourceversion = entry.version.clone();
    let binaryversion = opts
        .force_version
        .clone()
        .unwrap_or_else(|| entry.version.clone());
    if entry.binary_only {
        // binNMU: source version comes from previous changelog entry.
        if let Some((_, prev_ver)) = changelog_entry_version_at(&changelog_text, true) {
            sourceversion = prev_ver;
        }
    }
    let _ = sourceversion;
    let sourceversion_eff = strip_bin_nmu(&sourceversion);

    // --- substvars ---
    let mut sv = Substvars::new();
    sv.msg_prefix = format!("package {}: ", pkg.get("Package").unwrap_or(""));
    for (k, v) in &opts.substvar_marks {
        sv.set_as_used(k, v);
    }
    for f in &opts.substvar_files {
        sv.load_file(f)?;
    }
    let substvars_path = PathBuf::from("debian/substvars");
    if opts.substvar_files.is_empty() && substvars_path.exists() {
        sv.load_file(&substvars_path)?;
    }
    // version substvars
    sv.set_as_auto("binary:Version", &binaryversion);
    sv.set_as_auto("source:Version", &sourceversion_eff);
    sv.set_as_auto(
        "source:Upstream-Version",
        &upstream_version(&sourceversion_eff),
    );
    sv.set(
        "Source-Version",
        &binaryversion,
        ATTR_USED | ATTR_AUTO | ATTR_AGED,
    );
    // vendor substvars
    let vendor = detect_vendor();
    sv.set_as_auto("vendor:Name", &vendor);
    sv.set_as_auto("vendor:Id", &vendor.to_lowercase());
    // arch substvar
    let host = opts.host_arch.clone().unwrap_or_else(host_arch);
    sv.set_as_auto("Arch", &host);
    // description substvars from source Description
    if let Some(desc) = source.get("Description") {
        let mut parts = desc.splitn(2, '\n');
        sv.set_as_auto("source:Synopsis", parts.next().unwrap_or(""));
        sv.set_as_auto("source:Extended-Description", parts.next().unwrap_or(""));
    }
    // S:<field> substvars for each source field
    for (k, v) in &source.fields {
        sv.set_as_auto(&format!("S:{}", capitalize_field(k)), v);
    }

    // --- build output stanza ---
    let mut out = Stanza::default();

    // Source stanza fields (except Source/Description) that are allowed
    // in CTRL_DEB transfer as-is.
    for (k, _) in &source.fields {
        let canon = capitalize_field(k);
        if canon == "Source" || canon == "Description" {
            continue;
        }
        transfer_field(source, &mut out, &canon);
    }

    // Changelog fields (Version handled separately; Maintainer excluded).
    for (k, v) in &entry.header_fields {
        let canon = capitalize_field(k);
        if canon == "Source" || canon == "Version" || canon == "Maintainer" {
            continue;
        }
        if DEB_ALLOWED.iter().any(|f| f.eq_ignore_ascii_case(&canon)) {
            out.set(&canon, v);
        }
    }

    // Binary stanza fields.
    let mut dep_values: Vec<(String, String)> = Vec::new();
    for (k, v) in &pkg.fields {
        let canon = capitalize_field(k);
        match canon.as_str() {
            "Architecture" => {
                // all stays all; otherwise resolve to host arch (must be
                // listed or error).
                let val = v.trim();
                if val == "all" {
                    out.set("Architecture", "all");
                } else {
                    // arch list: space/comma separated, host must appear.
                    let tokens: Vec<&str> = val
                        .split([' ', ','])
                        .map(|t| t.trim())
                        .filter(|t| !t.is_empty())
                        .collect();
                    if !tokens.iter().any(|t| arch_token_matches(t, &host)) {
                        return Err(GenFailure::new(format!(
                            "current host architecture '{host}' does not appear in package '{}' architecture list ({})",
                            pkg.get("Package").unwrap_or(""),
                            tokens.join(" ")
                        )));
                    }
                    out.set("Architecture", &host);
                }
            }
            "Package" | "Version" => {} // set below
            _ => {
                if let Some(kind) = dep_field_kind(&canon) {
                    dep_values.push((canon, v.clone()));
                    let _ = kind;
                } else {
                    transfer_field(pkg, &mut out, &canon);
                }
            }
        }
    }

    // Version (binary or forced).
    out.set("Version", &binaryversion);
    out.set("Package", pkg.get("Package").unwrap());

    // Dependency fields second pass (substvars then parse/eval/render).
    let reduce_arch = out.get("Architecture") != Some("all");
    let profiles = opts.profiles.clone();
    for (field, raw) in &dep_values {
        let (expanded, mut w) = sv.substvars(raw);
        for x in w.drain(..) {
            warnings.push(format!(
                "{field} field of package {}: {x}",
                pkg.get("Package").unwrap_or("")
            ));
        }
        let union = dep_field_kind(field) == Some("union");
        let parsed = match parse_dep_field(&expanded, union) {
            Ok(p) => p,
            Err(bad) => {
                warnings.push(format!("can't parse dependency {bad}"));
                return Err(GenFailure {
                    message: format!(
                        "parsing package '{}' {field} field: {expanded}",
                        pkg.get("Package").unwrap_or("")
                    ),
                    warnings,
                });
            }
        };
        // Evaluate qualifiers per dep; union fields keep single deps.
        let mut new_groups = Vec::new();
        for group in &parsed.groups {
            let mut kept = Vec::new();
            for d in group {
                if let Some(dd) = eval_dep_quals(d, &host, &profiles, reduce_arch) {
                    kept.push(dd);
                }
            }
            if !kept.is_empty() {
                new_groups.push(kept);
            }
        }
        if !new_groups.is_empty() {
            let rendered = render_dep_field(&DepField {
                groups: new_groups,
                union,
            });
            if !rendered.is_empty() {
                out.set(field, &rendered);
            }
        }
        // arch:all must not retain arch-specific deps
        if !reduce_arch {
            // (qualifiers preserved verbatim; arch restrictions are an error
            // only when they exist — checked below on rendered output)
        }
    }
    // arch:all error check: rendered dep fields containing '['
    if !reduce_arch {
        for (k, v) in out.fields.clone() {
            if dep_field_kind(&k).is_some() && v.contains('[') {
                return Err(GenFailure::new(format!(
                    "the {k} field contains an arch-specific dependency but the package '{}' is architecture all",
                    pkg.get("Package").unwrap_or("")
                )));
            }
        }
    }

    // --- Source field ---
    let source_name = source.get("Source").unwrap();
    let pkg_name = pkg.get("Package").unwrap();
    let verdiff = binaryversion != sourceversion_eff;
    if pkg_name != source_name || verdiff {
        let mut sv_field = source_name.to_string();
        if verdiff {
            sv_field.push_str(&format!(" ({sourceversion_eff})"));
        }
        out.set("Source", &sv_field);
    }

    // --- Installed-Size ---
    if sv.get("Installed-Size").is_none() {
        let size = compute_installed_size(&opts.build_dir);
        sv.set_as_auto("Installed-Size", &size.to_string());
    }
    if let Some(extra) = sv.get("Extra-Size") {
        let extra_n: u64 = extra.trim().parse().unwrap_or(0);
        let cur: u64 = sv
            .get("Installed-Size")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        sv.set_as_auto("Installed-Size", &(cur + extra_n).to_string());
    }
    if let Some(sz) = sv.get("Installed-Size") {
        out.set("Installed-Size", sz);
    }

    // --- overrides / removes ---
    for (k, v) in &opts.overrides {
        out.set(k, v);
    }
    for k in &opts.removes {
        out.remove(k);
    }

    // --- apply substvars to all field values ---
    let mut final_fields: Vec<(String, String)> = Vec::new();
    for (k, v) in &out.fields {
        let (expanded, mut w) = sv.substvars(v);
        for x in w.drain(..) {
            warnings.push(format!("{k}: {x}"));
        }
        final_fields.push((k.clone(), expanded));
    }
    let out_stanza = Stanza {
        fields: final_fields,
    };

    // Required/missing checks
    for f in ["Package", "Version", "Architecture"] {
        if out_stanza.get(f).is_none() {
            return Err(GenFailure::new(format!(
                "missing information for output field {f}"
            )));
        }
    }
    for f in ["Maintainer", "Description"] {
        if out_stanza.get(f).is_none() {
            warnings.push(format!("missing information for output field {f}"));
        }
    }

    // Package-Type handling (udeb strips Package-Type/Homepage)
    let pkg_type = out_stanza
        .get("Package-Type")
        .map(|s| s.to_string())
        .unwrap_or_else(|| "deb".into());
    let mut final_stanza = out_stanza;
    if pkg_type == "udeb" {
        final_stanza.remove("Package-Type");
        final_stanza.remove("Homepage");
    }

    // unused substvar warnings
    for w in sv.warn_unused() {
        warnings.push(w);
    }

    // filename: Package_version_arch.type, epoch stripped from version
    let mut ver = binaryversion.clone();
    if let Some((_, rest)) = ver.split_once(':') {
        ver = rest.to_string();
    }
    let ext = if pkg_type == "udeb" { "udeb" } else { "deb" };
    let filename = opts.force_filename.clone().unwrap_or_else(|| {
        format!(
            "{}_{}_{}.{}",
            final_stanza.get("Package").unwrap_or(""),
            ver,
            final_stanza.get("Architecture").unwrap_or(""),
            ext
        )
    });

    Ok(GenResult {
        control_text: render_stanza(&final_stanza),
        filename,
        files_section: final_stanza.get("Section").unwrap_or("-").to_string(),
        files_priority: final_stanza.get("Priority").unwrap_or("-").to_string(),
        auto_built: final_stanza.get("Auto-Built-Package") == Some("yes"),
        warnings,
    })
}

/// Debian package name legality (Dpkg::Package::pkg_name_is_illegal).
pub fn pkg_name_is_illegal(name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("may not be empty string".into());
    }
    if let Some(c) = name
        .chars()
        .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '+' | '.')))
    {
        return Some(format!("character '{c}' not allowed"));
    }
    if !name.chars().next().unwrap().is_ascii_alphanumeric() {
        return Some("must start with an alphanumeric character".into());
    }
    None
}

/// Detect vendor from DEB_VENDOR env or /etc/dpkg/origins/default.
fn detect_vendor() -> String {
    if let Ok(v) = std::env::var("DEB_VENDOR") {
        if !v.is_empty() {
            return v;
        }
    }
    for dir in ["/etc/dpkg/origins", "debian"] {
        let p = PathBuf::from(dir).join("default");
        if let Ok(text) = fs::read_to_string(&p) {
            for line in text.lines() {
                if let Some(v) = line.strip_prefix("Vendor:") {
                    let v = v.trim();
                    if !v.is_empty() {
                        return v.to_string();
                    }
                }
            }
        }
    }
    "Default".into()
}

/// Update `debian/files`: remove existing entries for this package/type/arch
/// and append the new control filename with section/priority.
pub fn update_files_list(
    files_path: &Path,
    result: &GenResult,
    package: &str,
    arch: &str,
) -> Result<(), String> {
    let mut lines: Vec<String> = if files_path.exists() {
        fs::read_to_string(files_path)
            .map_err(|e| e.to_string())?
            .lines()
            .map(|l| l.to_string())
            .collect()
    } else {
        Vec::new()
    };
    // Remove entries for same package+arch (files format: filename section
    // priority; filename embeds pkg_ver_arch).
    let prefix = format!("{}_", package);
    lines.retain(|l| {
        let fname = l.split_whitespace().next().unwrap_or("");
        !(fname.starts_with(&prefix)
            && (fname.contains(&format!("_{arch}.")) || fname.contains("_all.")))
    });
    lines.push(format!(
        "{} {} {}",
        result.filename, result.files_section, result.files_priority
    ));
    fs::write(files_path, lines.join("\n") + "\n").map_err(|e| e.to_string())
}
