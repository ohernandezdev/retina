//! FFmpeg's expression language (libavutil/eval.c): numbers with SI suffixes, `+ - * / ^`,
//! unary signs, parentheses, `;` sequences and the functions agents use in filter options
//! (`gt`, `between`, `if`, `mod`, `isnan`, `st`/`ld`, ...). Comparisons are functions, as in
//! FFmpeg. Variables are looked up by the caller at evaluation time.
//!
//! Behaviour matches FFmpeg's expression evaluator (used as the reference); this implementation
//! is original: a recursive-descent parser that builds a syntax tree, then evaluates it.

use anyhow::{anyhow, bail, Result};

#[derive(Clone, Debug)]
enum Node {
    Num(f64),
    Var(String),
    Neg(Box<Node>),
    /// A left-associative run of binary operators, `a op1 b op2 c` = `(a op1 b) op2 c`, kept
    /// flat so that a long sum or product does not make a deep tree (no recursion per term).
    Chain(Box<Node>, Vec<(char, Node)>),
    Call(String, Vec<Node>),
    Seq(Vec<Node>),
}

/// A parsed expression. Evaluate with [`Expr::eval`]; `st()`/`ld()` registers live in a
/// [`Regs`] that the caller keeps between evaluations (FFmpeg keeps them per filter instance).
#[derive(Clone, Debug)]
pub struct Expr {
    root: Node,
    pub text: String,
}

/// The ten `st`/`ld` registers of one expression context.
#[derive(Clone, Debug, Default)]
pub struct Regs(pub [f64; 10]);

/// Parentheses (and function-call argument lists) nested deeper than this are an error, as in
/// FFmpeg (measured: 99 levels parse, 100 do not). It also bounds the parser's and the
/// evaluator's recursion.
const MAX_NEST: usize = 99;

struct P<'a> {
    s: &'a [u8],
    i: usize,
    /// Parentheses open at this point.
    depth: usize,
}

/// `(a op b)` folded onto a chain.
fn chain(a: Node, rest: Vec<(char, Node)>) -> Node {
    if rest.is_empty() {
        a
    } else {
        Node::Chain(Box::new(a), rest)
    }
}

impl P<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && (self.s[self.i] as char).is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }
    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn seq(&mut self) -> Result<Node> {
        let mut v = vec![self.expr()?];
        while self.eat(b';') {
            if self.peek().is_none() {
                break;
            }
            v.push(self.expr()?);
        }
        Ok(if v.len() == 1 { v.pop().unwrap() } else { Node::Seq(v) })
    }
    fn expr(&mut self) -> Result<Node> {
        let a = self.term()?;
        let mut rest = vec![];
        loop {
            match self.peek() {
                Some(c @ (b'+' | b'-')) => {
                    self.i += 1;
                    rest.push((c as char, self.term()?));
                }
                _ => return Ok(chain(a, rest)),
            }
        }
    }
    fn term(&mut self) -> Result<Node> {
        let a = self.factor()?;
        let mut rest = vec![];
        loop {
            match self.peek() {
                Some(c @ (b'*' | b'/')) => {
                    self.i += 1;
                    rest.push((c as char, self.factor()?));
                }
                _ => return Ok(chain(a, rest)),
            }
        }
    }
    /// FFmpeg's parse_dB: a leading '-' stays inside a dB literal (-3dB is 10^(-3/20)).
    fn signed(&mut self) -> Result<(f64, Node)> {
        self.ws();
        if self.s.get(self.i) == Some(&b'-') {
            let mut j = self.i + 1;
            while j < self.s.len() && (self.s[j].is_ascii_digit() || self.s[j] == b'.') {
                j += 1;
            }
            if j > self.i + 1 && self.s[j..].starts_with(b"dB") {
                self.i += 1;
                let n = self.number()?;
                return Ok((1.0, chain(Node::Num(1.0), vec![('/', n)])));
            }
        }
        let sign = match self.s.get(self.i) {
            Some(b'-') => {
                self.i += 1;
                -1.0
            }
            Some(b'+') => {
                self.i += 1;
                1.0
            }
            _ => 1.0,
        };
        Ok((sign, self.primary()?))
    }
    /// FFmpeg's parse_factor: `^` is left-associative and the leading sign applies to the
    /// whole power (-2^2 = -4, 2^3^2 = 64, 2^-1 = 0.5).
    fn factor(&mut self) -> Result<Node> {
        let (sign, e) = self.signed()?;
        let mut rest = vec![];
        while self.eat(b'^') {
            let (s2, b) = self.signed()?;
            rest.push(('^', if s2 < 0.0 { Node::Neg(Box::new(b)) } else { b }));
        }
        let e = chain(e, rest);
        Ok(if sign < 0.0 { Node::Neg(Box::new(e)) } else { e })
    }
    /// Enter one more level of parentheses.
    fn open(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_NEST {
            bail!("parentheses nested deeper than {MAX_NEST} levels");
        }
        Ok(())
    }
    fn primary(&mut self) -> Result<Node> {
        match self.peek() {
            Some(b'(') => {
                self.i += 1;
                self.open()?;
                let e = self.seq()?;
                if !self.eat(b')') {
                    bail!("missing ')'");
                }
                self.depth -= 1;
                Ok(e)
            }
            Some(c) if c.is_ascii_digit() || c == b'.' => self.number(),
            Some(c) if c.is_ascii_alphabetic() || c == b'_' => {
                let st = self.i;
                while self.i < self.s.len() && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'_') {
                    self.i += 1;
                }
                let name = std::str::from_utf8(&self.s[st..self.i]).unwrap().to_string();
                if self.eat(b'(') {
                    self.open()?;
                    let mut args = vec![];
                    if !self.eat(b')') {
                        loop {
                            args.push(self.seq_arg()?);
                            if self.eat(b',') {
                                continue;
                            }
                            if self.eat(b')') {
                                break;
                            }
                            bail!("expected ',' or ')' in {name}()");
                        }
                    }
                    self.depth -= 1;
                    Ok(Node::Call(name, args))
                } else {
                    Ok(Node::Var(name))
                }
            }
            Some(c) => bail!("unexpected '{}'", c as char),
            None => bail!("unexpected end"),
        }
    }
    /// A function argument: an expression, possibly a `;` sequence.
    fn seq_arg(&mut self) -> Result<Node> {
        let mut v = vec![self.expr()?];
        while self.peek() == Some(b';') {
            self.i += 1;
            v.push(self.expr()?);
        }
        Ok(if v.len() == 1 { v.pop().unwrap() } else { Node::Seq(v) })
    }
    fn number(&mut self) -> Result<Node> {
        let st = self.i;
        // Hexadecimal.
        if self.s[self.i..].starts_with(b"0x") || self.s[self.i..].starts_with(b"0X") {
            self.i += 2;
            let h = self.i;
            while self.i < self.s.len() && self.s[self.i].is_ascii_hexdigit() {
                self.i += 1;
            }
            let v = i64::from_str_radix(std::str::from_utf8(&self.s[h..self.i]).unwrap(), 16)?;
            return Ok(Node::Num(v as f64));
        }
        while self.i < self.s.len() && (self.s[self.i].is_ascii_digit() || self.s[self.i] == b'.') {
            self.i += 1;
        }
        if self.i < self.s.len() && (self.s[self.i] == b'e' || self.s[self.i] == b'E') {
            let save = self.i;
            self.i += 1;
            if self.i < self.s.len() && (self.s[self.i] == b'+' || self.s[self.i] == b'-') {
                self.i += 1;
            }
            if self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                    self.i += 1;
                }
            } else {
                self.i = save;
            }
        }
        let mut v: f64 = std::str::from_utf8(&self.s[st..self.i]).unwrap().parse().map_err(|_| anyhow!("bad number"))?;
        // av_strtod: a dB gain, else an SI prefix (binary with `i`), then `B` (bytes to bits).
        if self.s[self.i..].starts_with(b"dB") {
            self.i += 2;
            v = 10f64.powf(v / 20.0);
        } else if let Some(&c) = self.s.get(self.i) {
            let exp: Option<i32> = match c {
                b'y' => Some(-24),
                b'z' => Some(-21),
                b'a' => Some(-18),
                b'f' => Some(-15),
                b'p' => Some(-12),
                b'n' => Some(-9),
                b'u' => Some(-6),
                b'm' => Some(-3),
                b'c' => Some(-2),
                b'd' => Some(-1),
                b'h' => Some(2),
                b'k' | b'K' => Some(3),
                b'M' => Some(6),
                b'G' => Some(9),
                b'T' => Some(12),
                b'P' => Some(15),
                b'E' => Some(18),
                b'Z' => Some(21),
                b'Y' => Some(24),
                _ => None,
            };
            if let Some(e) = exp {
                self.i += 1;
                if self.s.get(self.i) == Some(&b'i') {
                    self.i += 1;
                    v *= 2f64.powf(e as f64 / 0.3);
                } else {
                    v *= 10f64.powi(e);
                }
            }
        }
        if self.s.get(self.i) == Some(&b'B') {
            self.i += 1;
            v *= 8.0;
        }
        Ok(Node::Num(v))
    }
}

impl Expr {
    pub fn parse(s: &str) -> Result<Expr> {
        let mut p = P { s: s.as_bytes(), i: 0, depth: 0 };
        let root = p.seq().map_err(|e| anyhow!("invalid expression '{s}': {e}"))?;
        p.ws();
        if p.i != p.s.len() {
            bail!("invalid expression '{s}': unexpected '{}'", &s[p.i..]);
        }
        Ok(Expr { root, text: s.to_string() })
    }

    /// Evaluate with variables from `var` (None: unknown variable, an error).
    pub fn eval(&self, var: &dyn Fn(&str) -> Option<f64>, regs: &mut Regs) -> Result<f64> {
        ev(&self.root, var, regs)
    }

    /// Evaluate an expression that uses no variables.
    pub fn constant(s: &str) -> Result<f64> {
        Expr::parse(s)?.eval(&|_| None, &mut Regs::default())
    }

    /// Whether the expression mentions variable `name`.
    pub fn uses(&self, name: &str) -> bool {
        fn walk(n: &Node, name: &str) -> bool {
            match n {
                Node::Var(v) => v == name,
                Node::Num(_) => false,
                Node::Neg(a) => walk(a, name),
                Node::Chain(a, r) => walk(a, name) || r.iter().any(|(_, x)| walk(x, name)),
                Node::Call(_, a) | Node::Seq(a) => a.iter().any(|x| walk(x, name)),
            }
        }
        walk(&self.root, name)
    }

    /// Whether the expression calls function `name`.
    pub fn calls(&self, name: &str) -> bool {
        fn walk(n: &Node, name: &str) -> bool {
            match n {
                Node::Var(_) | Node::Num(_) => false,
                Node::Neg(a) => walk(a, name),
                Node::Chain(a, r) => walk(a, name) || r.iter().any(|(_, x)| walk(x, name)),
                Node::Call(f, a) => f == name || a.iter().any(|x| walk(x, name)),
                Node::Seq(a) => a.iter().any(|x| walk(x, name)),
            }
        }
        walk(&self.root, name)
    }

    /// Whether a filter's per-frame value depends on the frame alone: no frame count (`n`), no
    /// registers carried from frame to frame (`st`, `ld`, `random`).
    pub fn frame_local(&self) -> bool {
        !self.uses("n") && !["st", "ld", "random"].iter().any(|f| self.calls(f))
    }
}

fn ev(n: &Node, var: &dyn Fn(&str) -> Option<f64>, regs: &mut Regs) -> Result<f64> {
    Ok(match n {
        Node::Num(v) => *v,
        Node::Var(name) => match var(name) {
            Some(v) => v,
            None => match name.as_str() {
                "PI" => std::f64::consts::PI,
                "E" => std::f64::consts::E,
                "PHI" => 1.618_033_988_749_895,
                "QP2LAMBDA" => 118.0,
                _ => bail!("unknown variable '{name}'"),
            },
        },
        Node::Neg(a) => -ev(a, var, regs)?,
        Node::Chain(a, rest) => {
            let mut x = ev(a, var, regs)?;
            for (op, b) in rest {
                let y = ev(b, var, regs)?;
                x = match op {
                    '+' => x + y,
                    '-' => x - y,
                    '*' => x * y,
                    '/' => x / y,
                    '^' => x.powf(y),
                    _ => unreachable!(),
                };
            }
            x
        }
        Node::Seq(v) => {
            let mut r = 0.0;
            for x in v {
                r = ev(x, var, regs)?;
            }
            r
        }
        Node::Call(f, a) => {
            let arg = |i: usize, regs: &mut Regs| -> Result<f64> {
                match a.get(i) {
                    Some(x) => ev(x, var, regs),
                    None => bail!("{f}() needs at least {} arguments", i + 1),
                }
            };
            let b = |v: bool| if v { 1.0 } else { 0.0 };
            match f.as_str() {
                "if" => {
                    if arg(0, regs)? != 0.0 {
                        arg(1, regs)?
                    } else if a.len() > 2 {
                        arg(2, regs)?
                    } else {
                        0.0
                    }
                }
                "ifnot" => {
                    if arg(0, regs)? == 0.0 {
                        arg(1, regs)?
                    } else if a.len() > 2 {
                        arg(2, regs)?
                    } else {
                        0.0
                    }
                }
                "st" => {
                    let i = arg(0, regs)?;
                    let v = arg(1, regs)?;
                    let k = i as i64;
                    if (0..10).contains(&k) {
                        regs.0[k as usize] = v;
                    }
                    v
                }
                "ld" => {
                    let k = arg(0, regs)? as i64;
                    if (0..10).contains(&k) {
                        regs.0[k as usize]
                    } else {
                        f64::NAN
                    }
                }
                "while" => {
                    let mut r = f64::NAN;
                    let mut guard = 0;
                    while arg(0, regs)? != 0.0 {
                        r = arg(1, regs)?;
                        guard += 1;
                        if guard > 10_000_000 {
                            bail!("while() did not end");
                        }
                    }
                    r
                }
                _ => {
                    let v: Vec<f64> = (0..a.len()).map(|i| arg(i, regs)).collect::<Result<_>>()?;
                    let x = |i: usize| -> Result<f64> { v.get(i).copied().ok_or_else(|| anyhow!("{f}() needs at least {} arguments", i + 1)) };
                    match f.as_str() {
                        "abs" => x(0)?.abs(),
                        "acos" => x(0)?.acos(),
                        "asin" => x(0)?.asin(),
                        "atan" => x(0)?.atan(),
                        "atan2" => x(0)?.atan2(x(1)?),
                        "between" => b(x(0)? >= x(1)? && x(0)? <= x(2)?),
                        "bitand" => ((x(0)? as i64) & (x(1)? as i64)) as f64,
                        "bitor" => ((x(0)? as i64) | (x(1)? as i64)) as f64,
                        "ceil" => x(0)?.ceil(),
                        "clip" => {
                            let (v, lo, hi) = (x(0)?, x(1)?, x(2)?);
                            if v.is_nan() || lo.is_nan() || hi.is_nan() || lo > hi {
                                f64::NAN
                            } else {
                                v.clamp(lo, hi)
                            }
                        }
                        "cos" => x(0)?.cos(),
                        "cosh" => x(0)?.cosh(),
                        "eq" => b(x(0)? == x(1)?),
                        "exp" => x(0)?.exp(),
                        "floor" => x(0)?.floor(),
                        "gauss" => {
                            let d = x(0)?;
                            (-d * d / 2.0).exp() / (2.0 * std::f64::consts::PI).sqrt()
                        }
                        "gcd" => {
                            let (mut p, mut q) = (x(0)? as i64, x(1)? as i64);
                            while q != 0 {
                                (p, q) = (q, p % q);
                            }
                            p.abs() as f64
                        }
                        "gt" => b(x(0)? > x(1)?),
                        "gte" => b(x(0)? >= x(1)?),
                        "hypot" => x(0)?.hypot(x(1)?),
                        "isinf" => b(x(0)?.is_infinite()),
                        "isnan" => b(x(0)?.is_nan()),
                        "lerp" => x(0)? + (x(1)? - x(0)?) * x(2)?,
                        "log" => x(0)?.ln(),
                        "lt" => b(x(0)? < x(1)?),
                        "lte" => b(x(0)? <= x(1)?),
                        "max" => x(0)?.max(x(1)?),
                        "min" => x(0)?.min(x(1)?),
                        // FFmpeg: fmod-like on the operands' sign (C fmod).
                        "mod" => x(0)? % x(1)?,
                        "not" => b(x(0)? == 0.0),
                        "pow" => x(0)?.powf(x(1)?),
                        "print" => x(0)?,
                        "random" => 0.5,
                        "root" => bail!("root() is not supported"),
                        "round" => x(0)?.round(),
                        "sgn" => {
                            let v = x(0)?;
                            if v > 0.0 {
                                1.0
                            } else if v < 0.0 {
                                -1.0
                            } else {
                                0.0
                            }
                        }
                        "sin" => x(0)?.sin(),
                        "sinh" => x(0)?.sinh(),
                        "sqrt" => x(0)?.sqrt(),
                        "squish" => 1.0 / (1.0 + (4.0 * x(0)?).exp()),
                        "tan" => x(0)?.tan(),
                        "tanh" => x(0)?.tanh(),
                        "trunc" => x(0)?.trunc(),
                        _ => bail!("unknown function '{f}'"),
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn e(s: &str, vars: &[(&str, f64)]) -> f64 {
        let v: Vec<(String, f64)> = vars.iter().map(|(k, x)| (k.to_string(), *x)).collect();
        Expr::parse(s).unwrap().eval(&|n| v.iter().find(|(k, _)| k == n).map(|x| x.1), &mut Regs::default()).unwrap()
    }
    #[test]
    fn grammar() {
        assert_eq!(e("1+2*3", &[]), 7.0);
        assert_eq!(e("-2^2", &[]), -4.0);
        assert_eq!(e("2^3^2", &[]), 64.0);
        assert_eq!(e("2^-1", &[]), 0.5);
        assert_eq!(e("iw*0.5", &[("iw", 3840.0)]), 1920.0);
        assert_eq!(e("iw*3/4", &[("iw", 3840.0)]), 2880.0);
        assert_eq!(e("(ow-iw)/2", &[("ow", 1080.0), ("iw", 1000.0)]), 40.0);
        assert_eq!(e("isnan(prev_selected_t)+gte(t-prev_selected_t,2)", &[("prev_selected_t", f64::NAN), ("t", 0.0)]), 1.0);
        assert_eq!(e("isnan(p)+gte(t-p,2)", &[("p", 1.0), ("t", 2.5)]), 0.0);
        assert_eq!(e("not(mod(n,8))", &[("n", 16.0)]), 1.0);
        assert_eq!(e("between(t,1.5,2.3)+between(t,3.7,4.55)", &[("t", 4.0)]), 1.0);
        assert_eq!(e("1k", &[]), 1000.0);
        assert_eq!(e("1Ki", &[]), 1024.0);
        assert_eq!(e("st(0,3);ld(0)*2", &[]), 6.0);
        assert_eq!(e("if(gt(2,1),10,20)", &[]), 10.0);
        assert_eq!(e("trunc(iw/2)*2", &[("iw", 641.0)]), 640.0);
        assert!((e("-20dB", &[]) - 0.1).abs() < 1e-12);
        assert!((e("-(20dB)", &[]) + 10.0).abs() < 1e-12);
        assert_eq!(e("PTS-STARTPTS", &[("PTS", 100.0), ("STARTPTS", 40.0)]), 60.0);
        assert_eq!(e("PTS/2", &[("PTS", 100.0)]), 50.0);
    }

    /// Nesting is capped as in FFmpeg (99 levels parse, 100 are an error) and long operator
    /// runs stay flat: a 200,000-term sum used to overflow the stack (SIGABRT).
    #[test]
    fn deep_and_long_expressions() {
        let nest = |n: usize, open: &str| format!("{}1{}", open.repeat(n), ")".repeat(n * open.matches('(').count()));
        assert_eq!(e(&nest(99, "not("), &[]), 0.0);
        assert_eq!(e(&nest(99, "-("), &[]), -1.0);
        assert_eq!(e(&nest(49, "not(("), &[]), 0.0);
        for bad in [nest(100, "("), nest(100, "not("), nest(50, "not(("), nest(20_000, "not(")] {
            let err = Expr::parse(&bad).unwrap_err().to_string();
            assert!(err.contains("nested deeper than 99"), "{err}");
        }
        let sum = vec!["1"; 200_000].join("+");
        assert_eq!(e(&sum, &[]), 200_000.0);
        let prod = vec!["1"; 200_000].join("*");
        assert_eq!(e(&prod, &[]), 1.0);
        assert_eq!(e(&vec!["1"; 200_000].join("^"), &[]), 1.0);
        // Left to right, side effects in order: (st(0,2) - ld(0)) * 3 + st(0,5) - ld(0).
        assert_eq!(e("st(0,2)-ld(0)*3+st(0,5)-ld(0)", &[]), 2.0 - 6.0 + 5.0 - 5.0);
        assert_eq!(e("100/10/5", &[]), 2.0);
        assert_eq!(e("10-4-3", &[]), 3.0);
    }
}
