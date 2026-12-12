//! The calculator's arithmetic: + - * / with precedence, parentheses and unary minus, in f64.
//! Recursive descent over a tiny grammar; no eval, no allocation beyond the token list.
//!
//!   expr   = term (('+' | '-') term)*
//!   term   = factor (('*' | '/') factor)*
//!   factor = '-' factor | '+' factor | number | '(' expr ')'

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Op(char),
}

fn tokenize(s: &str) -> Result<Vec<Tok>, String> {
    let mut out = Vec::new();
    let chars: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '0'..='9' | '.' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    i += 1;
                }
                let text: String = chars[start..i].iter().collect();
                out.push(Tok::Num(text.parse().map_err(|_| format!("bad number {text}"))?));
                continue;
            }
            '+' | '-' | '*' | '/' | '(' | ')' => out.push(Tok::Op(c)),
            '×' => out.push(Tok::Op('*')),
            '÷' => out.push(Tok::Op('/')),
            _ => return Err(format!("unexpected {c}")),
        }
        i += 1;
    }
    Ok(out)
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> Option<Tok> {
        self.toks.get(self.pos).copied()
    }
    fn expr(&mut self) -> Result<f64, String> {
        let mut v = self.term()?;
        while let Some(Tok::Op(op @ ('+' | '-'))) = self.peek() {
            self.pos += 1;
            let r = self.term()?;
            v = if op == '+' { v + r } else { v - r };
        }
        Ok(v)
    }
    fn term(&mut self) -> Result<f64, String> {
        let mut v = self.factor()?;
        while let Some(Tok::Op(op @ ('*' | '/'))) = self.peek() {
            self.pos += 1;
            let r = self.factor()?;
            v = if op == '*' { v * r } else { v / r };
        }
        Ok(v)
    }
    fn factor(&mut self) -> Result<f64, String> {
        self.depth += 1;
        if self.depth > 200 {
            return Err("too deep".into());
        }
        let r = match self.peek() {
            Some(Tok::Op('-')) => {
                self.pos += 1;
                self.factor().map(|v| -v)
            }
            Some(Tok::Op('+')) => {
                self.pos += 1;
                self.factor()
            }
            Some(Tok::Num(n)) => {
                self.pos += 1;
                Ok(n)
            }
            Some(Tok::Op('(')) => {
                self.pos += 1;
                let v = self.expr()?;
                if self.peek() != Some(Tok::Op(')')) {
                    return Err("missing )".into());
                }
                self.pos += 1;
                Ok(v)
            }
            _ => Err("incomplete".into()),
        };
        self.depth -= 1;
        r
    }
}

/// Evaluate; Err for malformed input, division by zero or overflow.
pub fn eval(s: &str) -> Result<f64, String> {
    let toks = tokenize(s)?;
    if toks.is_empty() {
        return Err("empty".into());
    }
    let mut p = Parser { toks, pos: 0, depth: 0 };
    let v = p.expr()?;
    if p.pos != p.toks.len() {
        return Err("trailing input".into());
    }
    if !v.is_finite() {
        return Err("not a number".into());
    }
    Ok(v)
}

/// Show a result: up to 12 significant digits, no trailing zeros, exponent for huge or tiny values.
pub fn format(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let a = v.abs();
    if !(1e-9..1e15).contains(&a) {
        let e = format!("{v:.9e}");
        let (m, x) = e.split_once('e').unwrap_or((&e, "0"));
        let m = if m.contains('.') { m.trim_end_matches('0').trim_end_matches('.') } else { m };
        return format!("{m}e{x}");
    }
    let digits = 12 - (a.log10().floor() as i32 + 1);
    let mut s = format!("{v:.*}", digits.clamp(0, 12) as usize);
    if s.contains('.') {
        s = s.trim_end_matches('0').trim_end_matches('.').to_owned();
    }
    if s == "-0" {
        s = "0".into();
    }
    s
}

/// What the screen shows: the result, or "Error".
pub fn evaluate(s: &str) -> String {
    eval(s).map(format).unwrap_or_else(|_| "Error".into())
}

/// The running preview under the expression: empty while it is incomplete.
pub fn preview(s: &str) -> String {
    eval(s).map(format).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_and_parentheses() {
        assert_eq!(evaluate("12+3*2"), "18");
        assert_eq!(evaluate("(12+3)*2"), "30");
        assert_eq!(evaluate("2*-3"), "-6");
        assert_eq!(evaluate("-(2+3)"), "-5");
        assert_eq!(evaluate("10/4"), "2.5");
        assert_eq!(evaluate("8÷2×3"), "12");
    }

    #[test]
    fn floating_point_is_shown_clean() {
        assert_eq!(evaluate("0.1+0.2"), "0.3");
        assert_eq!(evaluate("1/3"), "0.333333333333");
        assert_eq!(evaluate("2/3*3"), "2");
        assert_eq!(evaluate("1e3"), "Error");
    }

    #[test]
    fn errors_do_not_panic() {
        for bad in ["", "1/0", "0/0", "(1+2", "1+", "*2", "1..2", "abc", "1)"] {
            assert_eq!(evaluate(bad), "Error", "{bad}");
        }
        assert_eq!(preview("1+"), "");
        assert_eq!(preview("1+2"), "3");
        // deep nesting is refused, not a stack overflow
        assert_eq!(evaluate(&"(".repeat(10_000)), "Error");
    }

    #[test]
    fn big_and_small() {
        assert_eq!(evaluate("99999999999*99999"), "9.9999e15");
        assert_eq!(evaluate("1/1000000000000"), "1e-12");
        assert_eq!(evaluate("123456789*1000"), "123456789000");
    }
}
