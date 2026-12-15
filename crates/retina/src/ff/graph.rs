//! FFmpeg's filtergraph grammar (libavfilter/graphparser.c):
//!
//! ```text
//! graph   = chain { ";" chain }
//! chain   = filter { "," filter }
//! filter  = { "[" label "]" } name [ "@" id ] [ "=" args ] { "[" label "]" }
//! ```
//!
//! Quoting and escaping follow `av_get_token`: `'...'` is literal and `\x` is `x`, applied once
//! when the graph is split (`args` up to an unquoted `[ ] , ;`) and once more when the options
//! are split on `:`. So `select='gte(t\,2)'` and `drawtext=text='%{pts\:hms}'` arrive as
//! `gte(t,2)` and `%{pts:hms}`, as in FFmpeg.
//!
//! Quoting and escaping were checked against FFmpeg's filtergraph parser.

use anyhow::{bail, Result};

const WS: &[u8] = b" \n\t\r";

/// Read one token from the front of `s`, up to (not including) the first byte of `term` that
/// is neither quoted nor escaped, applying one level of unquoting. Written from the rules in
/// FFmpeg's user documentation, ffmpeg-utils "Quoting and escaping": `\x` is a literal `x`,
/// `'...'` is literal text, unprotected white space at both ends is dropped.
fn get_token(s: &mut &str, term: &str) -> String {
    let bytes = s.as_bytes();
    let stop = term.as_bytes();
    let mut i = 0;
    while i < bytes.len() && WS.contains(&bytes[i]) {
        i += 1;
    }
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len() - i);
    // Length of `out` that is protected (ends with a quoted or escaped byte): trailing white
    // space is trimmed only beyond it.
    let mut keep = 0usize;
    while i < bytes.len() && !stop.contains(&bytes[i]) {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                out.push(bytes[i + 1]);
                i += 2;
                keep = out.len();
            }
            b'\'' => {
                i += 1;
                let close = bytes[i..].iter().position(|&b| b == b'\'').map_or(bytes.len(), |p| i + p);
                out.extend_from_slice(&bytes[i..close]);
                keep = out.len();
                i = (close + 1).min(bytes.len());
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    while out.len() > keep && out.last().is_some_and(|b| WS.contains(b)) {
        out.pop();
    }
    *s = &s[i..];
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// One filter of a chain, as written.
#[derive(Clone, Debug, PartialEq)]
pub struct FilterSpec {
    pub name: String,
    /// `name@id`, when given.
    pub id: Option<String>,
    /// The argument string after the graph-level unescaping (options are split later).
    pub args: Option<String>,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
}

/// A parsed filtergraph: chains in order.
#[derive(Clone, Debug, PartialEq)]
pub struct Graph {
    pub chains: Vec<Vec<FilterSpec>>,
}

fn labels(s: &mut &str) -> Result<Vec<String>> {
    let mut out = vec![];
    loop {
        *s = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if !s.starts_with('[') {
            return Ok(out);
        }
        let Some(end) = s.find(']') else { bail!("unterminated label in filtergraph: {s}") };
        let name = s[1..end].trim();
        if name.is_empty() {
            bail!("empty label '[]' in filtergraph");
        }
        out.push(name.to_string());
        *s = &s[end + 1..];
    }
}

/// Parse a `-vf`, `-af` or `-filter_complex` string.
pub fn parse(text: &str) -> Result<Graph> {
    let mut s = text;
    let mut chains = vec![];
    let mut chain = vec![];
    loop {
        let inputs = labels(&mut s)?;
        s = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
        let name_tok = get_token(&mut s, "=,;[");
        if name_tok.is_empty() {
            if inputs.is_empty() && s.is_empty() && chain.is_empty() && chains.is_empty() {
                bail!("empty filtergraph");
            }
            bail!("no filter name in filtergraph near '{s}'");
        }
        let (name, id) = match name_tok.split_once('@') {
            Some((n, i)) => (n.to_string(), Some(i.to_string())),
            None => (name_tok, None),
        };
        let args = if s.starts_with('=') {
            s = &s[1..];
            Some(get_token(&mut s, "[],;"))
        } else {
            None
        };
        let outputs = labels(&mut s)?;
        chain.push(FilterSpec { name, id, args, inputs, outputs });
        s = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
        match s.as_bytes().first() {
            None => {
                chains.push(std::mem::take(&mut chain));
                break;
            }
            Some(b',') => s = &s[1..],
            Some(b';') => {
                s = &s[1..];
                chains.push(std::mem::take(&mut chain));
                if s.trim().is_empty() {
                    break;
                }
            }
            Some(_) => bail!("unexpected text in filtergraph: '{s}'"),
        }
    }
    Ok(Graph { chains })
}

/// A filter's options: `key=value` pairs and positional values, split on `:` with the second
/// level of unescaping. Positional values are given names from the filter's shorthand list.
#[derive(Clone, Debug, Default)]
pub struct Opts {
    pairs: Vec<(String, String)>,
    /// The names a filter has asked for, shared by the copies it keeps: an option that was given
    /// and that nothing asked for is refused ([`Opts::unread`]).
    read: std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
}

impl Opts {
    /// Split `args` and name the positional values after `shorthand` (in order), as FFmpeg's
    /// `av_opt_set_from_string` does. A positional value after a named one is an error.
    pub fn parse(args: Option<&str>, shorthand: &[&str]) -> Result<Opts> {
        let mut pairs = vec![];
        let Some(mut s) = args else { return Ok(Opts::default()) };
        let mut pos = 0usize;
        let mut named = false;
        while !s.is_empty() {
            // `key=value` when the text up to the first unescaped '=' or ':' is a key.
            let key_end = s.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '/' || c == '.'));
            let is_pair = key_end.is_some_and(|k| k > 0 && s.as_bytes()[k] == b'=');
            if is_pair {
                let k = key_end.unwrap();
                let key = s[..k].to_string();
                s = &s[k + 1..];
                let v = get_token(&mut s, ":");
                pairs.push((key, v));
                named = true;
            } else {
                let v = get_token(&mut s, ":");
                if named {
                    bail!("positional value '{v}' after a named option");
                }
                let Some(k) = shorthand.get(pos) else { bail!("too many positional values (at '{v}')") };
                pairs.push((k.to_string(), v));
                pos += 1;
            }
            if s.starts_with(':') {
                s = &s[1..];
            }
        }
        Ok(Opts { pairs, ..Default::default() })
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.read.lock().unwrap().insert(k.to_string());
        self.pairs.iter().rev().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
    /// The value of an option with several names: the last one given, as in FFmpeg.
    pub fn any(&self, ks: &[&str]) -> Option<&str> {
        self.read.lock().unwrap().extend(ks.iter().map(|k| k.to_string()));
        self.pairs.iter().rev().find(|(a, _)| ks.contains(&a.as_str())).map(|(_, v)| v.as_str())
    }
    /// The same options and one more; what is read of either counts for both.
    pub fn with(&self, k: &str, v: &str) -> Opts {
        let mut o = self.clone();
        o.pairs.push((k.to_string(), v.to_string()));
        o
    }
    /// Options that were given and that the filter never asked for.
    pub fn unread(&self) -> Vec<&str> {
        let read = self.read.lock().unwrap();
        self.keys().filter(|k| !read.contains(*k)).collect()
    }
    pub fn pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.pairs.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.pairs.iter().map(|(k, _)| k.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tokens() {
        let mut s = "a\\,b,c";
        assert_eq!(get_token(&mut s, ","), "a,b");
        assert_eq!(s, ",c");
        let mut s = " 'x y' :z";
        assert_eq!(get_token(&mut s, ":"), "x y");
    }
    #[test]
    fn agent_sheet_chain() {
        let g = parse(r"select='isnan(prev_selected_t)+gte(t-prev_selected_t\,0.5)',scale=400:-2,drawtext=text='%{pts\:hms}':x=6:y=6:fontsize=20:fontcolor=white:box=1:boxcolor=black@0.6,tile=4x4:padding=4:margin=4").unwrap();
        let c = &g.chains[0];
        assert_eq!(c.len(), 4);
        assert_eq!(c[0].name, "select");
        let o = Opts::parse(c[0].args.as_deref(), &["expr", "outputs"]).unwrap();
        assert_eq!(o.get("expr"), Some("isnan(prev_selected_t)+gte(t-prev_selected_t,0.5)"));
        let o = Opts::parse(c[1].args.as_deref(), &["w", "h"]).unwrap();
        assert_eq!((o.get("w"), o.get("h")), (Some("400"), Some("-2")));
        let o = Opts::parse(c[2].args.as_deref(), &[]).unwrap();
        assert_eq!(o.get("text"), Some("%{pts:hms}"));
        assert_eq!(o.get("boxcolor"), Some("black@0.6"));
        let o = Opts::parse(c[3].args.as_deref(), &["layout"]).unwrap();
        assert_eq!(o.get("layout"), Some("4x4"));
        assert_eq!(o.get("margin"), Some("4"));
    }
    #[test]
    fn complex_labels() {
        let g = parse("[0:v]scale=640:-2[a];[1:v]scale=640:-2[b];[a][b]hstack").unwrap();
        assert_eq!(g.chains.len(), 3);
        assert_eq!(g.chains[2][0].inputs, vec!["a", "b"]);
        assert_eq!(g.chains[0][0].outputs, vec!["a"]);
        let g = parse("fps=12,scale=480:-2:flags=lanczos,split[a][b];[a]palettegen[p];[b][p]paletteuse").unwrap();
        assert_eq!(g.chains[0][2].outputs, vec!["a", "b"]);
        let o = Opts::parse(g.chains[0][1].args.as_deref(), &["w", "h"]).unwrap();
        assert_eq!(o.get("flags"), Some("lanczos"));
    }
    #[test]
    fn expressions_with_colons() {
        let g = parse("crop=iw*0.5:ih*0.7:0:ih*0.1").unwrap();
        let o = Opts::parse(g.chains[0][0].args.as_deref(), &["w", "h", "x", "y"]).unwrap();
        assert_eq!(o.get("y"), Some("ih*0.1"));
        let g = parse("pad=1080:1920:(ow-iw)/2:(oh-ih)/2:black").unwrap();
        let o = Opts::parse(g.chains[0][0].args.as_deref(), &["w", "h", "x", "y", "color"]).unwrap();
        assert_eq!(o.get("x"), Some("(ow-iw)/2"));
        assert_eq!(o.get("color"), Some("black"));
        let g = parse("silencedetect=n=-50dB:d=0.3").unwrap();
        let o = Opts::parse(g.chains[0][0].args.as_deref(), &[]).unwrap();
        assert_eq!(o.get("n"), Some("-50dB"));
    }
}
