use serde::{Deserialize, Serialize};

use super::{
    Diagnostic, TexRange,
    lex::Kind,
    syntax::{Cursor, Label, MacroUse, Macros},
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Formula {
    pub mode: MathMode,
    pub rows: Vec<MathRow>,
    pub macros: Vec<MacroUse>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MathRow {
    pub cells: Vec<Vec<Atom>>,
    pub label: Option<Label>,
    pub ranges: Vec<TexRange>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MathMode {
    Inline,
    Display,
    Equation,
    EquationStar,
    Align,
    AlignStar,
}

impl MathMode {
    pub(super) fn environment(env: &str) -> Option<Self> {
        Some(match env {
            "equation" => Self::Equation,
            "equation*" => Self::EquationStar,
            "align" => Self::Align,
            "align*" => Self::AlignStar,
            _ => return None,
        })
    }

    fn alignment(self) -> bool {
        matches!(self, Self::Align | Self::AlignStar)
    }

    fn numbered(self) -> bool {
        matches!(self, Self::Equation | Self::Align)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Atom {
    Symbol { text: String },
    Number { digits: String },
    Group { body: Vec<Atom> },
    Command { name: String, arguments: Vec<Vec<Atom>> },
    Expansion { body: Vec<Atom> },
    Subscript { body: Box<Atom> },
    Superscript { body: Box<Atom> },
}

pub(super) fn parse(cursor: &mut Cursor<'_, '_>, macros: &Macros) -> Result<Formula, Diagnostic> {
    let (mode, close, environment) = match cursor.peek().unwrap() {
        Kind::Character('$') => (MathMode::Inline, Kind::Character('$'), None),
        Kind::Command("(") => (MathMode::Inline, Kind::Command(")"), None),
        Kind::Command("[") => (MathMode::Display, Kind::Command("]"), None),
        Kind::Command("begin") => {
            let env = cursor.environment("begin")?;
            let mode = MathMode::environment(&env).ok_or_else(|| {
                cursor.error("unsupported_environment", format!("unsupported environment {env}"))
            })?;
            (mode, Kind::Command("end"), Some(env))
        }
        _ => unreachable!(),
    };
    if environment.is_none() {
        cursor.bump();
    }
    let mut uses = Vec::new();
    let mut parser = Parser { cursor, macros, uses: &mut uses, remaining: 4096 };
    let mut rows = Vec::new();
    loop {
        let start = parser.cursor.index;
        let mut row = MathRow { cells: Vec::new(), label: None, ranges: Vec::new() };
        loop {
            row.cells.push(parser.sequence(&close, mode.alignment(), mode.numbered(), 0)?);
            if mode.numbered() && parser.cursor.peek() == Some(Kind::Command("label")) {
                row.label = Some(parser.cursor.label()?);
                parser.cursor.skip();
                if !matches!(parser.cursor.peek(), Some(ref kind) if *kind == close)
                    && !(mode.alignment() && parser.cursor.peek() == Some(Kind::Command("\\")))
                {
                    return Err(parser.cursor.error("formula_label", "a formula label must end its row"));
                }
            }
            if !mode.alignment() || !parser.cursor.eat(Kind::Character('&')) {
                break;
            }
        }
        if row.cells.iter().all(Vec::is_empty) {
            return Err(parser.cursor.error("empty_formula", "empty formula or alignment row"));
        }
        row.ranges = parser.cursor.ranges(start);
        rows.push(row);
        if !mode.alignment() || !parser.cursor.eat(Kind::Command("\\")) {
            break;
        }
    }
    if let Some(env) = environment {
        if parser.cursor.environment("end")? != env {
            return Err(parser.cursor.error("math_boundary", "display environment closes with a different name"));
        }
    } else {
        parser.cursor.expect(close, "math_boundary")?;
    }
    Ok(Formula { mode, rows, macros: uses })
}

pub(super) fn macro_body(cursor: &mut Cursor<'_, '_>) -> Result<Vec<Atom>, Diagnostic> {
    let mut uses = Vec::new();
    let empty = Macros::new();
    let mut parser = Parser { cursor, macros: &empty, uses: &mut uses, remaining: 128 };
    let body = parser.required_group(0)?;
    if body.is_empty() {
        return Err(parser.cursor.error("macro_definition", "empty replacement text"));
    }
    Ok(body)
}

pub(super) fn builtin(name: &str) -> bool {
    command_arity(name).is_some() || command_symbol(name).is_some()
}

struct Parser<'a, 'b, 's> {
    cursor: &'a mut Cursor<'b, 's>,
    macros: &'a Macros,
    uses: &'a mut Vec<MacroUse>,
    remaining: usize,
}

impl Parser<'_, '_, '_> {
    fn sequence(
        &mut self, close: &Kind<'_>, alignment: bool, label: bool, depth: usize,
    ) -> Result<Vec<Atom>, Diagnostic> {
        let mut body = Vec::new();
        let mut scripts = (false, false);
        loop {
            self.cursor.skip();
            let Some(kind) = self.cursor.peek() else { break };
            if &kind == close || (alignment && matches!(kind, Kind::Character('&') | Kind::Command("\\")))
                || (label && kind == Kind::Command("label"))
            {
                break;
            }
            if matches!(kind, Kind::Character('_' | '^')) {
                let mark = if kind == Kind::Character('_') { &mut scripts.0 } else { &mut scripts.1 };
                if body.is_empty() || *mark {
                    return Err(self.cursor.error("math_script", "script is missing its base or is repeated"));
                }
                *mark = true;
                self.spend(1, depth)?;
                self.cursor.bump();
                self.cursor.skip();
                let argument = Box::new(self.atom(depth + 1, true)?);
                body.push(if kind == Kind::Character('_') {
                    Atom::Subscript { body: argument }
                } else {
                    Atom::Superscript { body: argument }
                });
            } else {
                scripts = (false, false);
                body.push(self.atom(depth, false)?);
            }
        }
        Ok(body)
    }

    fn required_group(&mut self, depth: usize) -> Result<Vec<Atom>, Diagnostic> {
        self.cursor.skip_local();
        self.cursor.expect(Kind::Character('{'), "math_argument")?;
        let body = self.sequence(&Kind::Character('}'), false, false, depth + 1)?;
        self.cursor.expect(Kind::Character('}'), "math_argument")?;
        Ok(body)
    }

    fn spend(&mut self, count: usize, depth: usize) -> Result<(), Diagnostic> {
        if depth >= 32 || count > self.remaining {
            return Err(self.cursor.error("math_limit", "formula nesting or expansion exceeds the profile limit"));
        }
        self.remaining -= count;
        Ok(())
    }

    fn atom(&mut self, depth: usize, single: bool) -> Result<Atom, Diagnostic> {
        self.spend(1, depth)?;
        let start = self.cursor.index;
        match self.cursor.peek() {
            Some(Kind::Character('{')) => Ok(Atom::Group { body: self.required_group(depth)? }),
            Some(Kind::Character(ch)) if ch.is_ascii_digit() => {
                self.cursor.bump();
                let mut digits = String::from(ch);
                if !single {
                    while let Some(Kind::Character(digit)) = self.cursor.peek() {
                        if !digit.is_ascii_digit() || self.cursor.input.tokens[self.cursor.index - 1].bytes.end
                            != self.cursor.input.tokens[self.cursor.index].bytes.start
                        {
                            break;
                        }
                        self.cursor.bump();
                        digits.push(digit);
                    }
                }
                Ok(Atom::Number { digits })
            }
            Some(Kind::Character(ch)) if symbol(ch) => {
                self.cursor.bump();
                Ok(Atom::Symbol { text: ch.into() })
            }
            Some(Kind::Command(name)) => {
                if let Some(symbol) = command_symbol(name) {
                    self.cursor.bump();
                    return Ok(Atom::Symbol { text: symbol.into() });
                }
                if let Some(arity) = command_arity(name) {
                    self.cursor.bump();
                    let arguments = (0..arity).map(|_| self.required_group(depth)).collect::<Result<_, _>>()?;
                    return Ok(Atom::Command { name: name.into(), arguments });
                }
                if let Some(definition) = self.macros.get(name) {
                    if single {
                        return Err(self.cursor.error("math_script", "a macro used in a script needs braces"));
                    }
                    // Each registered replacement is independently bounded at definition time.
                    self.spend(128, depth)?;
                    self.cursor.bump();
                    self.uses.push(MacroUse {
                        name: name.into(), invocation: self.cursor.ranges(start),
                        definition_index: definition.index,
                        definition: definition.definition.clone(),
                    });
                    return Ok(Atom::Expansion { body: definition.form.clone() });
                }
                Err(self.cursor.error("unsupported_math_command", format!("unsupported math command \\{name}")))
            }
            _ => Err(self.cursor.error("unsupported_math_token", "unsupported token in formula")),
        }
    }
}

fn symbol(ch: char) -> bool {
    ch.is_ascii_alphabetic()
        || "+-=<>*/().,;:!|[]∀∃∈∉≤≥≠∧∨→⇒↔∞∑∏×⋅αβγδεθλμπρστφω".contains(ch)
}

fn command_arity(name: &str) -> Option<usize> {
    match name {
        "frac" => Some(2),
        "sqrt" | "mathbb" | "mathrm" => Some(1),
        _ => None,
    }
}

fn command_symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "forall" => "∀",
        "exists" => "∃",
        "in" => "∈",
        "notin" => "∉",
        "le" | "leq" => "≤",
        "ge" | "geq" => "≥",
        "ne" | "neq" => "≠",
        "land" | "wedge" => "∧",
        "lor" | "vee" => "∨",
        "to" | "rightarrow" => "→",
        "Rightarrow" => "⇒",
        "leftrightarrow" => "↔",
        "infty" => "∞",
        "sum" => "∑",
        "prod" => "∏",
        "times" => "×",
        "cdot" => "⋅",
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" => "ε",
        "theta" => "θ",
        "lambda" => "λ",
        "mu" => "μ",
        "pi" => "π",
        "rho" => "ρ",
        "sigma" => "σ",
        "tau" => "τ",
        "phi" => "φ",
        "omega" => "ω",
        _ => return None,
    })
}
