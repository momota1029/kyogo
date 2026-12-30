//! Bind direct aliases to their literal source. No macro expansion or
//! loading of files named by a TeX command is needed for these forms.
use std::collections::BTreeMap;

use super::Usage;

#[derive(PartialEq, Eq, Clone, Copy)]
enum Kind {
    Alphabet,
    FixedAbs,
    Native,
    Inner,
}

pub(super) struct Binding {
    range: [usize; 2],
    target: String,
    kind: Kind,
}

impl Binding {
    pub(super) fn matches(&self, u: &Usage, y: &str, after: &str) -> bool {
        let span = match self.kind {
            Kind::Alphabet => u.alphabet,
            Kind::FixedAbs | Kind::Native => u.native,
            Kind::Inner => u.inner,
        };
        if span != Some(self.range) || [u.inner, u.alphabet, u.native].iter().flatten().count() != 1
        {
            return false;
        }
        if self.kind == Kind::Alphabet {
            return self.target == y.trim();
        }
        (y == self.target && after.starts_with('('))
            || (self.kind == Kind::FixedAbs && y == "fixed" && after.starts_with("(| "))
    }
}

// Control words in source order, excluding comments and escaped backslashes.
pub(super) fn commands(src: &str) -> impl Iterator<Item = (usize, &str)> {
    src.split_inclusive('\n')
        .scan(0, |at, line| {
            let offset = *at;
            *at += line.len();
            Some((offset, line))
        })
        .flat_map(|(offset, line)| {
            let mut chars = line.char_indices().peekable();
            std::iter::from_fn(move || {
                while let Some((at, c)) = chars.next() {
                    match c {
                        '%' => {
                            chars.by_ref().for_each(drop);
                            return None;
                        }
                        '\\' => {
                            let Some((_, first)) = chars.next() else {
                                break;
                            };
                            if !first.is_ascii_alphabetic() {
                                continue;
                            }
                            while chars.next_if(|(_, ch)| ch.is_ascii_alphabetic()).is_some() {}
                            let end = chars.peek().map_or(line.len(), |(pos, _)| *pos);
                            return Some((offset + at, &line[at + 1..end]));
                        }
                        _ => {}
                    }
                }
                None
            })
        })
}

fn group(s: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    let mut escaped = false;
    let mut comment = false;
    let s = s.strip_prefix('{')?;
    for (i, c) in s.char_indices() {
        if comment {
            comment = c != '\n';
            continue;
        }
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' if depth == 0 => return Some((&s[..i], &s[i + 1..])),
            '}' => depth -= 1,
            '%' => comment = true,
            _ => {}
        }
    }
    None
}

fn alias<'a>(decl: &'a str, cmd: &str) -> Option<(&'a str, usize, Kind, String)> {
    let rest = &decl[cmd.len() + 1..];
    let rest = rest.strip_prefix('*').unwrap_or(rest).trim_start();
    let (name, tail) = if rest.starts_with('{') {
        let (raw, tail) = group(rest)?;
        (raw.trim().strip_prefix('\\')?, tail)
    } else {
        let raw = rest.strip_prefix('\\')?;
        raw.split_at(raw.bytes().take_while(u8::is_ascii_alphabetic).count())
    };
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let tail = tail.trim_start();
    let (args, tail) = if let Some(tail) = tail.strip_prefix("[0]") {
        (0, tail)
    } else if let Some(tail) = tail
        .strip_prefix("[1]")
        .or_else(|| tail.strip_prefix("#1").filter(|t| !t.starts_with('#')))
    {
        (1, tail)
    } else if let Some(tail) = tail
        .strip_prefix("[2]")
        .or_else(|| tail.strip_prefix("#1#2"))
    {
        (2, tail)
    } else {
        (0, tail)
    };
    let (raw, rest) = group(tail.trim_start())?;
    let length = decl.len() - rest.len();
    let (kind, target) = match args {
        0 => {
            let word = raw.trim().strip_prefix('\\')?;
            let (font, value) =
                word.split_at(word.bytes().take_while(u8::is_ascii_alphabetic).count());
            let value = value.trim_start();
            let glyph = match group(value) {
                Some((g, "")) => g,
                _ => value,
            };
            if glyph.len() != 1 || !glyph.as_bytes()[0].is_ascii_alphanumeric() {
                return None;
            }
            let font = match font {
                "mathbb" => "bb",
                "mathcal" => "cal",
                "mathscr" => "scr",
                "mathfrak" => "frak",
                "mathbf" => "bold",
                "mathtt" => "mono",
                "mathsf" => "sans",
                "mathit" => "italic",
                "mathnormal" => "normal",
                _ => return None,
            };
            (Kind::Alphabet, format!("{font}({glyph})"))
        }
        1 => {
            let body = raw.split_whitespace().collect::<String>();
            match (name, body.as_str()) {
                ("abs", r"\lvert#1\rvert" | "|#1|") => (Kind::FixedAbs, "abs".to_owned()),
                (
                    "abs",
                    r"\left\lvert#1\right\rvert" | r"\left|#1\right|" | r"\left\vert#1\right\vert",
                ) => (Kind::Native, "abs".to_owned()),
                ("arrow", r"\vec{#1}") | ("sans", r"\mathsf{#1}") => {
                    (Kind::Native, name.to_owned())
                }
                ("norm", r"\left\lVert#1\right\rVert" | r"\left\|#1\right\|") => {
                    (Kind::Native, "norm".to_owned())
                }
                _ => return None,
            }
        }
        _ => {
            // An inner product has exactly these tokens. A TeX comment can
            // contain closing braces but does not split the original span.
            let body = raw
                .lines()
                .map(|line| line.split('%').next().unwrap())
                .flat_map(str::split_whitespace)
                .collect::<String>();
            if body != r"\langle#1,#2\rangle" {
                return None;
            }
            (Kind::Inner, "inner".to_owned())
        }
    };
    Some((name, length, kind, target))
}

pub(super) fn bindings(preamble: &str) -> BTreeMap<&str, Binding> {
    let mut result = BTreeMap::new();
    let mut end = 0;
    let mut literal = None;
    for (at, cmd) in commands(preamble) {
        if at < end {
            continue;
        }
        // A code sample can follow the real declaration with the same name.
        // It contributes no aliases and must not shadow an earlier definition.
        if matches!(cmd, "begin" | "end")
            && preamble[..at]
                .rsplit('\n')
                .next()
                .unwrap()
                .trim()
                .is_empty()
            && let Some((env, _)) = group(preamble[at + cmd.len() + 1..].trim_start())
        {
            if cmd == "end" && literal == Some(env) {
                literal = None;
            } else if cmd == "begin"
                && literal.is_none()
                && matches!(
                    env,
                    "verbatim" | "verbatim*" | "lstlisting" | "minted" | "comment"
                )
            {
                literal = Some(env);
            }
        }
        if literal.is_some()
            || !matches!(
                cmd,
                "newcommand" | "renewcommand" | "providecommand" | "def" | "gdef"
            )
        {
            continue;
        }
        if let Some((name, len, kind, target)) = alias(&preamble[at..], cmd) {
            end = at + len;
            result.insert(
                name,
                Binding {
                    range: [at, end],
                    kind,
                    target,
                },
            );
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_examples_and_comments_cannot_supply_or_replace_an_alias() {
        let tex = r"\newcommand*{\R} [0] {\mathbb R}
% \newcommand{\R}{\mathbb{Z}}
\begin{verbatim}
\newcommand{\R}{\mathbb{N}}
\end{verbatim}
\begin{lstlisting}
\newcommand{\S}{\mathcal{S}}
\end{lstlisting}";
        let aliases = bindings(tex);
        assert_eq!(aliases.len(), 1);
        assert_eq!(aliases["R"].target, "bb(R)");
        assert_eq!(aliases["R"].range, [0, tex.find('\n').unwrap()]);
        let names: Vec<_> = commands("\\R % \\R\n\\\\R \\%\\R")
            .map(|(_, name)| name)
            .collect();
        assert_eq!(names, ["R", "R"]);
    }

    #[test]
    fn direct_calls_require_the_declared_wrapper_and_both_inner_arguments() {
        let tex = r"\newcommand{\sans}[1]{\mathsf{ #1 }}
\newcommand{\arrow}[1]{\vec{#1}}
\newcommand{\abs}[1]{\left\vert#1\right\vert}
\newcommand{\ip}[2]{\langle #1,% ignore } here
 #2\rangle}
\newcommand{\incorrect}[2]{\langle #1,#1\rangle}
\newcommand{\other}[1]{\vec{#1}}";
        let aliases = bindings(tex);
        assert_eq!(aliases.len(), 4);
        for name in ["arrow", "sans", "abs"] {
            assert_eq!(aliases[name].target, name);
            assert!(aliases[name].kind == Kind::Native);
        }
        let ip = &aliases["ip"];
        assert!(ip.kind == Kind::Inner);
        assert_eq!(
            ip.range,
            [
                tex.find(r"\newcommand{\ip}").unwrap(),
                tex.find("\n\\newcommand{\\incorrect}").unwrap(),
            ]
        );
    }
}
