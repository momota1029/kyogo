//! Verify the optional index against the two *original* buffers. The index is
//! a graph of references, never a reason to execute the edited manuscript.
mod bindings;
use super::{Item, Result, changes::Delta, invalid, revision};
use crate::schema::canonical_json;
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
pub(super) struct Index {
    definitions: Vec<Definition>,
    formulas: Vec<Formula>,
}

#[derive(Deserialize)]
struct Definition {
    name: String,
    yu_name: String,
    arity: u8,
    #[serde(flatten)]
    span: Span,
    uses: Vec<Usage>,
}

#[derive(Deserialize)]
struct Formula {
    item: usize,
    kind: String,
    #[serde(flatten)]
    span: Span,
    uses: Vec<Usage>,
    reason: Option<String>,
}

#[derive(Deserialize)]
struct Usage {
    name: String,
    alphabet: Option<[usize; 2]>,
    native: Option<[usize; 2]>,
    inner: Option<[usize; 2]>,
    #[serde(flatten)]
    span: Span,
}

#[derive(Deserialize)]
struct Span {
    start: usize,
    end: usize,
    yu_start: usize,
    yu_end: usize,
}

#[derive(Serialize)]
pub struct Recheck<'a> {
    /// Zero-based indices in the sidecar's math.formulas and items.
    pub formula: usize,
    pub item: usize,
    pub direct: bool,
    /// Changed TeX names (without a backslash) on the original dependency paths.
    pub definitions: BTreeSet<&'a str>,
    pub uncertain: bool,
}

// Absence means an older map. An explicit null or a partially present index
// must not silently disable dependency checks.
pub(super) fn read_index<'de, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Index>, D::Error> {
    let mut value = Value::deserialize(d)?;
    let hash = value.as_object_mut().and_then(|o| o.remove("revision"));
    let canonical = canonical_json(&value).map_err(D::Error::custom)?;
    if hash.as_ref().and_then(Value::as_str) != Some(&revision(&canonical)) {
        return Err(D::Error::custom("invalid Yumark math index revision"));
    }
    serde_json::from_value(value)
        .map(Some)
        .map_err(D::Error::custom)
}

impl Span {
    fn slices<'a>(&self, tex: &'a str, yu: &'a str) -> Result<(&'a str, &'a str)> {
        match (
            tex.get(self.start..self.end),
            yu.get(self.yu_start..self.yu_end),
        ) {
            (Some(t), Some(y)) if !t.is_empty() && !y.is_empty() => Ok((t, y)),
            _ => Err(invalid("invalid math span")),
        }
    }

    fn contains(&self, inner: &Self) -> bool {
        self.start <= inner.start
            && inner.end <= self.end
            && self.yu_start <= inner.yu_start
            && inner.yu_end <= self.yu_end
    }
}

fn check_uses(
    tex: &str,
    yu: &str,
    owner: &Span,
    uses: &[Usage],
    emitted: &BTreeMap<&str, &Definition>,
    aliases: &BTreeMap<&str, bindings::Binding>,
) -> Result<()> {
    let text = &yu[owner.yu_start..owner.yu_end];
    // Match the actual zero-argument and unary call shapes. Text atoms
    // inside quotes cannot introduce extra edges.
    let mut quoted = false;
    let mut calls = text.char_indices().filter_map(|(pos, c)| {
        if c == '"' {
            quoted = !quoted;
        }
        if quoted || !c.is_ascii_alphabetic() || text[..pos].ends_with(char::is_alphanumeric) {
            return None;
        }
        let word = &text[pos..];
        let (name, tail) = word.split_at(word.bytes().take_while(u8::is_ascii_alphabetic).count());
        let call = emitted.get(name).map_or_else(
            || name.starts_with("texm") && tail.starts_with(['(', ';']),
            |d| {
                if d.arity == 0 {
                    text[..pos].ends_with('\\') && tail.starts_with(';')
                } else {
                    tail.starts_with('(')
                }
            },
        );
        call.then_some(owner.yu_start + pos)
    });
    let mut direct = bindings::commands(&tex[owner.start..owner.end])
        .filter(|(_, name)| aliases.contains_key(*name))
        .map(|(pos, _)| owner.start + pos);
    let mut last = (owner.start, owner.yu_start);
    for u in uses {
        let s = &u.span;
        let (t, y) = s.slices(tex, yu)?;
        if !owner.contains(s)
            || s.start < last.0
            || s.yu_start < last.1
            || t.strip_prefix('\\') != Some(&u.name)
            || tex[s.end..].starts_with(|ch: char| ch.is_ascii_alphabetic())
        {
            return Err(invalid("invalid math dependency or token"));
        }
        if u.inner.is_some() || u.alphabet.is_some() || u.native.is_some() {
            if direct.next() != Some(s.start)
                || !aliases
                    .get(u.name.as_str())
                    .is_some_and(|a| a.matches(u, y, &yu[s.yu_end..owner.yu_end]))
            {
                return Err(invalid("invalid direct math alias"));
            }
        } else if calls.next() != Some(s.yu_start)
            || emitted.get(y).is_none_or(|d| d.name != u.name)
            || yu[s.yu_end..].starts_with(char::is_alphanumeric)
        {
            return Err(invalid("invalid math dependency or token"));
        }
        last = (s.end, s.yu_end);
    }
    if calls.next().is_some() || direct.next().is_some() {
        return Err(invalid("missing math dependency"));
    }
    Ok(())
}

impl Index {
    pub(super) fn validate(&self, tex: &str, yu: &str, items: &[Item]) -> Result<()> {
        let mut last = 0;
        let mut source_declarations = Vec::new();
        let mut emitted = BTreeMap::new();
        let mut by_tex = BTreeSet::new();
        let mut aliases = bindings::bindings(&tex[..items[0].start]);
        // Maps from older writers emitted a function even for a single letter.
        for d in &self.definitions {
            aliases.remove(d.name.as_str());
        }
        for d in &self.definitions {
            let (t, y) = d.span.slices(tex, yu)?;
            let param = if d.arity == 1 { " arg" } else { "" };
            if d.name.is_empty()
                || !d.name.bytes().all(|b| b.is_ascii_alphabetic())
                || !(d.yu_name == d.name
                    || d.yu_name.strip_suffix("Fn") == Some(&d.name)
                    || d.yu_name.strip_prefix("texm") == Some(&d.name))
                || d.arity > 1
                || d.span.end > items[0].start
                || d.span.yu_start < last
                || d.span.yu_end > items[0].yu_start
                || !t.starts_with('\\')
                || !t.ends_with('}')
                || !t[1..].split_once('\\').is_some_and(|(_, tail)| {
                    tail.strip_prefix(&d.name)
                        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphabetic()))
                })
                || !y
                    .strip_prefix(&format!("my {}{param} = ", d.yu_name))
                    .is_some_and(|body| {
                        body.starts_with("'$") && body.ends_with('$')
                            || d.arity == 1
                                && d.uses.is_empty()
                                && body.starts_with("highlight {")
                                && body.ends_with("} arg")
                    })
            {
                return Err(invalid("invalid math definition"));
            }
            // Definitions are emitted in topological order. Forward references
            // in the TeX input are harmless, cycles in the draft are not.
            check_uses(tex, yu, &d.span, &d.uses, &emitted, &aliases)?;
            last = d.span.yu_end;
            source_declarations.push((d.span.start, d.span.end));
            if !by_tex.insert(d.name.as_str()) || emitted.insert(d.yu_name.as_str(), d).is_some() {
                return Err(invalid("duplicate math definition"));
            }
        }
        source_declarations.sort_unstable();
        if source_declarations.windows(2).any(|p| p[0].1 > p[1].0) {
            return Err(invalid("overlapping math declarations"));
        }
        let mut previous = 0;
        for f in &self.formulas {
            let i = items
                .get(f.item)
                .ok_or_else(|| invalid("invalid formula item"))?;
            let s = &f.span;
            let (t, y) = s.slices(tex, yu)?;
            if s.start < previous
                || s.yu_start < last
                || s.start < i.start
                || s.end > i.end
                || s.yu_start < i.yu_start
                || s.yu_end > i.yu_end
            {
                return Err(invalid("invalid formula span or kind"));
            }
            previous = s.end;
            last = s.yu_end;
            let delimited = |open, close| t.starts_with(open) && t.ends_with(close);
            let markers = match f.kind.as_str() {
                "inline" => {
                    (delimited("$", "$") && !t.starts_with("$$")) || delimited(r"\(", r"\)")
                }
                "display" => {
                    delimited("$$", "$$")
                        || delimited(r"\[", r"\]")
                        || delimited(r"\begin{align*}", r"\end{align*}")
                }
                "subequations" => delimited(r"\begin{subequations}", r"\end{subequations}"),
                "equation" => {
                    t.strip_prefix(r"\begin")
                        .is_some_and(|s| s.trim_start().starts_with("{equation}"))
                        && t.ends_with(r"\end{equation}")
                }
                _ => false,
            };
            if !markers {
                return Err(invalid("invalid TeX formula delimiters"));
            }
            if let Some(reason) = &f.reason {
                if reason.trim().is_empty() || !f.uses.is_empty() {
                    return Err(invalid(
                        "unconverted formula requires a reason and no dependencies",
                    ));
                }
            } else {
                let mark = if f.kind == "inline" { "$" } else { "$$" };
                if !y.starts_with(mark)
                    || !y.ends_with(mark)
                    || f.kind == "inline" && y.starts_with("$$")
                    || f.kind == "subequations" && !y.starts_with("$$::")
                {
                    return Err(invalid("invalid formula delimiters"));
                }
                check_uses(tex, yu, s, &f.uses, &emitted, &aliases)?;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Impact<'a> {
    names: BTreeSet<&'a str>,
    uncertain: bool,
}

fn dependencies<'a>(known: &BTreeMap<&str, Impact<'a>>, uses: &[Usage]) -> Impact<'a> {
    let mut impact = Impact::default();
    for u in uses {
        // An inlined alphabet or native call has no editable definition.
        if u.alphabet.is_some() || u.native.is_some() || u.inner.is_some() {
            continue;
        }
        let parent = &known[u.name.as_str()];
        impact.names.extend(&parent.names);
        impact.uncertain |= parent.uncertain;
    }
    impact
}

impl Span {
    // A change may alter just a suffix of a generated identifier. Inspect the
    // whole adjacent word, including bytes omitted by the textual diff.
    fn edits(
        &self,
        edited: &str,
        delta: &Delta,
        uses: &[Usage],
        definition: bool,
        names: &BTreeSet<&str>,
    ) -> (bool, bool) {
        let changes = &delta.changes;
        let first = changes.partition_point(|c| c.yu_end <= self.yu_start);
        let mut direct = false;
        let crossing = delta.moved.partition_point(|r| r.end <= self.yu_start);
        let mut uncertain = delta
            .moved
            .get(crossing)
            .is_some_and(|r| r.start < self.yu_end);
        for c in &changes[first..] {
            if c.yu_start >= self.yu_end
                && !(definition && c.yu_start == self.yu_end && c.yu_start == c.yu_end)
            {
                break;
            }
            direct = true;
            let left = edited[..c.edited_start]
                .trim_end_matches(char::is_alphanumeric)
                .len();
            let right = edited.len()
                - edited[c.edited_end..]
                    .trim_start_matches(char::is_alphanumeric)
                    .len();
            uncertain |= c.yu_start <= self.yu_start
                || c.yu_end >= self.yu_end
                || edited[left..right].contains("texm")
                || edited[left..right]
                    .split(|c: char| !c.is_ascii_alphabetic())
                    .any(|word| names.contains(word))
                || uses
                    .iter()
                    .any(|u| c.yu_start < u.span.yu_end && u.span.yu_start < c.yu_end);
        }
        (direct, uncertain)
    }
}

impl Index {
    pub(super) fn recheck<'a>(&'a self, edited: &str, delta: &Delta) -> Vec<Recheck<'a>> {
        if delta.changes.is_empty() {
            return vec![];
        }
        // A new declaration can shadow an existing one without touching any
        // old span. Never assume a unique binding after such an edit.
        let mut declarations = BTreeMap::new();
        let mut words = edited.split_whitespace().peekable();
        while let Some(word) = words.next() {
            if word == "my"
                && let Some(next) = words.peek()
            {
                let name = next
                    .split(|c: char| !c.is_ascii_alphabetic())
                    .next()
                    .unwrap_or_default();
                *declarations.entry(name).or_insert(0usize) += 1;
            }
        }
        let names = self
            .definitions
            .iter()
            .map(|d| d.yu_name.as_str())
            .collect();
        let mut known = BTreeMap::new();
        for d in &self.definitions {
            let mut affected = dependencies(&known, &d.uses);
            let (direct, uncertain) = d.span.edits(edited, delta, &d.uses, true, &names);
            let ambiguous = declarations.get(d.yu_name.as_str()) != Some(&1);
            if direct || uncertain || ambiguous {
                affected.names.insert(d.name.as_str());
                affected.uncertain |= uncertain || ambiguous;
            }
            known.insert(d.name.as_str(), affected);
        }
        let mut result = Vec::new();
        for (formula, f) in self.formulas.iter().enumerate() {
            let affected = dependencies(&known, &f.uses);
            let (direct, uncertain) = f.span.edits(edited, delta, &f.uses, false, &names);
            if direct || uncertain || !affected.names.is_empty() {
                result.push(Recheck {
                    formula,
                    item: f.item,
                    direct,
                    definitions: affected.names,
                    uncertain: uncertain || affected.uncertain,
                });
            }
        }
        result
    }
}
