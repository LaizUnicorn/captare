//! Evaluator for ShareX custom uploader syntax (`{json:data.link}`, `{regex:…|1}`, …).
//!
//! Behaviour follows ShareX's `ShareXCustomUploaderSyntaxParser` (ShareX 13.7.2 up to
//! the current 22.x, whose syntax has not changed since), with a few deliberate
//! leniencies so that files written by hand keep working:
//!
//! * `{` only starts a function when it is followed by a known function name and then
//!   `:` or `}` (ShareX treats every `{` as a function and fails on unknown names), so
//!   literal JSON such as `{"a":1}` passes through unchanged.
//! * A backslash escapes only `{`, `}`, `|` and `\`; before any other character it is
//!   kept (ShareX drops it). `\\w` therefore means `\w` in both programs, while `\w`
//!   works in Captare only - [`crate::sxcu::sharex_issues`] reports such spots.
//! * A missing `{json:…}`/`{xml:…}` value is an error (ShareX substitutes an empty
//!   string), so a wrong path is reported instead of producing a broken URL.
//!
//! Input is untrusted (it comes from `.sxcu` files and server responses), so evaluation
//! is bounded: nesting depth, output size, regex size and backtracking are all capped,
//! and no function touches the filesystem, environment or network.

use anyhow::{anyhow, bail, Result};
use base64::Engine;
use rand::Rng;
use serde_json::Value;

const MAX_DEPTH: usize = 16;
const MAX_OUTPUT: usize = 1024 * 1024;
const REGEX_SIZE_LIMIT: usize = 256 * 1024;
const REGEX_BACKTRACK_LIMIT: usize = 200_000;
/// Steps of a compiled pattern: one that calls itself (`\g0`) has no end without it.
const REGEX_PROGRAM_LIMIT: usize = 5_000;
const MAX_XML_NODES: usize = 200_000;
const MAX_JSON_MATCHES: usize = 10_000;
/// Nesting of a JSON path's filters (`!`, parentheses, filters in filters).
const MAX_FILTER_DEPTH: usize = 32;

/// An interactive syntax function that needs the user: `{inputbox}`/`{prompt}`,
/// `{select}` and `{outputbox}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Interaction {
    /// Ask for a line of text. `None` from the handler means "cancelled".
    Input { title: String, default: String },
    /// Let the user pick one of `choices`. `None` means "cancelled".
    Select { choices: Vec<String> },
    /// Show `text` (the handler's return value is ignored).
    Output { title: String, text: String },
}

/// Shows an [`Interaction`] and blocks until the user answers.
pub type InteractFn<'a> = &'a (dyn Fn(Interaction) -> Option<String> + Sync);

/// Values available to the evaluator.
#[derive(Default, Clone, Copy)]
pub struct Ctx<'a> {
    pub response: Option<&'a str>,
    pub response_url: Option<&'a str>,
    pub headers: &'a [(String, String)],
    pub filename: Option<&'a str>,
    pub input: Option<&'a str>,
    pub output_url: Option<&'a str>,
    /// Percent-encode `{filename}` and `{input}` (ShareX does this in the request URL
    /// and in the URL / thumbnail / deletion / error fields).
    pub url_encode: bool,
    /// Dialogs for `{inputbox}`, `{select}` and `{outputbox}`. Without one, `{select}`
    /// takes its first choice, `{inputbox:title|default}` its default and `{outputbox}`
    /// is only printed.
    pub interact: Option<InteractFn<'a>>,
}

/// The syntax functions, as ShareX names them (`prompt` is an alias of `inputbox`).
pub const FUNCTIONS: &[&str] = &[
    "response", "responseurl", "header", "json", "xml", "regex", "filename", "input", "outputurl", "random", "select",
    "inputbox", "prompt", "outputbox", "base64",
];

pub fn eval(template: &str, ctx: &Ctx) -> Result<String> {
    eval_depth(template, ctx, 0)
}

fn eval_depth(s: &str, ctx: &Ctx, depth: usize) -> Result<String> {
    if depth > MAX_DEPTH {
        bail!("custom uploader syntax nested too deeply");
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' if i + 1 < chars.len() && matches!(chars[i + 1], '{' | '}' | '|' | '\\') => {
                out.push(chars[i + 1]);
                i += 2;
            }
            '{' if starts_function(&chars[i + 1..]) => {
                let end = matching_brace(&chars, i).ok_or_else(|| anyhow!("unbalanced '{{' in {s:?}"))?;
                let inner: String = chars[i + 1..end].iter().collect();
                out.push_str(&call(&inner, ctx, depth)?);
                i = end + 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
        if out.len() > MAX_OUTPUT {
            bail!("custom uploader output too large");
        }
    }
    Ok(out)
}

/// Like ShareX, `{` only starts a function when followed by a known function name and
/// then `:` or `}`; anything else (e.g. JSON in a request body) is literal text.
fn starts_function(rest: &[char]) -> bool {
    let name: String = rest.iter().take_while(|c| c.is_ascii_alphanumeric()).collect();
    let next = rest.get(name.len());
    matches!(next, Some(':') | Some('}')) && FUNCTIONS.contains(&name.to_ascii_lowercase().as_str())
}

fn matching_brace(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Split on top-level unescaped `|` (not inside nested `{}`), keeping escapes intact
/// so each piece can be evaluated afterwards.
fn split_args(s: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut depth = 0usize;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        let last = parts.last_mut().expect("never empty");
        match c {
            '\\' => {
                last.push(c);
                if let Some(n) = chars.next() {
                    last.push(n);
                }
            }
            '{' => {
                depth += 1;
                last.push(c);
            }
            '}' => {
                depth = depth.saturating_sub(1);
                last.push(c);
            }
            '|' if depth == 0 => parts.push(String::new()),
            c => last.push(c),
        }
    }
    parts
}

fn call(inner: &str, ctx: &Ctx, depth: usize) -> Result<String> {
    let (name, rest) = match inner.find(':') {
        Some(p) => (&inner[..p], Some(&inner[p + 1..])),
        None => (inner, None),
    };
    let name = name.trim().to_ascii_lowercase();
    let args: Vec<String> = match rest {
        Some(r) => split_args(r).into_iter().map(|a| eval_depth(&a, ctx, depth + 1)).collect::<Result<_>>()?,
        None => Vec::new(),
    };
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let response = || ctx.response.ok_or_else(|| anyhow!("{{{name}}} needs a response"));
    let encode = |v: &str| if ctx.url_encode { crate::http::pct(v) } else { v.to_string() };
    // Which expression found nothing in the answer.
    let found = |what: &str, r: Result<String>| {
        match &r {
            Ok(v) if v.is_empty() => log::debug!("{{{name}:{}}} gave nothing", crate::http::snippet(what)),
            Err(e) => log::debug!("{{{name}:{}}} failed: {e:#}", crate::http::snippet(what)),
            _ => {}
        }
        r
    };
    match name.as_str() {
        "response" => Ok(response()?.to_string()),
        "responseurl" => Ok(ctx.response_url.unwrap_or_default().to_string()),
        "header" => found(arg(0), Ok(ctx.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(arg(0))).map(|(_, v)| v.clone()).unwrap_or_default())),
        "json" => {
            let (input, path) = if args.len() >= 2 { (arg(0).to_string(), arg(1)) } else { (response()?.to_string(), arg(0)) };
            found(path, json_path(&input, path))
        }
        "xml" => {
            let (input, path) = if args.len() >= 2 { (arg(0).to_string(), arg(1)) } else { (response()?.to_string(), arg(0)) };
            found(path, xml_path(&input, path))
        }
        "regex" => {
            let (input, pattern, group) = match args.len() {
                0 => bail!("{{regex}} needs a pattern"),
                1 => (response()?.to_string(), arg(0), ""),
                2 => (response()?.to_string(), arg(0), arg(1)),
                _ => (arg(0).to_string(), arg(1), arg(2)),
            };
            found(pattern, regex_match(&input, pattern, group))
        }
        "filename" => Ok(encode(ctx.filename.unwrap_or_default())),
        "input" => Ok(encode(ctx.input.unwrap_or_default())),
        "outputurl" => Ok(ctx.output_url.unwrap_or_default().to_string()),
        "random" => {
            if args.is_empty() {
                bail!("{{random}} needs choices");
            }
            Ok(args[rand::rng().random_range(0..args.len())].clone())
        }
        "select" => {
            let choices: Vec<String> = args.iter().filter(|a| !a.is_empty()).cloned().collect();
            if choices.is_empty() {
                return Ok(String::new());
            }
            match ctx.interact {
                Some(f) if choices.len() > 1 => f(Interaction::Select { choices }).ok_or_else(|| crate::Cancelled("selection cancelled").into()),
                _ => Ok(choices[0].clone()),
            }
        }
        "prompt" | "inputbox" => {
            let title = if args.is_empty() { "Input".to_string() } else { arg(0).to_string() };
            match ctx.interact {
                Some(f) => f(Interaction::Input { title, default: arg(1).to_string() }).ok_or_else(|| crate::Cancelled("input cancelled").into()),
                // No dialog available (command line): use the default value, if any.
                None if args.len() >= 2 => Ok(arg(1).to_string()),
                None => bail!("{{{name}}} needs a default value when no dialog can be shown"),
            }
        }
        "outputbox" => {
            let (title, text) = if args.len() >= 2 { (arg(0), arg(1)) } else { ("", arg(0)) };
            if !text.is_empty() {
                let title = if title.is_empty() { "Output" } else { title };
                match ctx.interact {
                    Some(f) => {
                        f(Interaction::Output { title: title.to_string(), text: text.to_string() });
                    }
                    // Not into the log: it can be the whole answer.
                    None => eprintln!("{title}: {text}"),
                }
            }
            Ok(String::new())
        }
        "base64" => Ok(base64::engine::general_purpose::STANDARD.encode(arg(0))),
        _ => bail!("unknown custom uploader function {{{name}}}"),
    }
}

/// Escape `s` so it is literal text in a syntax field.
pub fn escape_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '{' | '}' | '|') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

// ---------------------------------------------------------------------------- Legacy syntax

/// Convert legacy `$…$` syntax (ShareX 13.7.1 and older) to modern syntax:
/// `$json:a.b$` → `{json:a.b}`, `$regex:1,1$` (index into the pre-12.4 `RegexList`)
/// → `{regex:<pattern>|1}`, `$regex:pattern|1$` → `{regex:pattern|1}`. Literal braces,
/// pipes and backslashes outside the tokens are escaped. A `RegexList` index that does
/// not exist becomes an empty string.
pub fn convert_legacy(s: &str, regex_list: &[String]) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('$') {
        out.push_str(&escape_literal(&rest[..start]));
        let after = &rest[start + 1..];
        let Some(end) = after.find('$') else {
            out.push('$');
            rest = after;
            continue;
        };
        let inner = &after[..end];
        let (name, args) = match inner.find(':') {
            Some(p) => (&inner[..p], Some(&inner[p + 1..])),
            None => (inner, None),
        };
        let lname = name.to_ascii_lowercase();
        if !FUNCTIONS.contains(&lname.as_str()) || lname == "outputurl" {
            out.push('$');
            rest = after;
            continue;
        }
        let esc_args = |a: &str| a.replace('{', "\\{").replace('}', "\\}");
        match (lname.as_str(), args) {
            ("regex", Some(a)) if !regex_list.is_empty() && is_regex_ref(a) => {
                let mut it = a.splitn(2, ',');
                let idx: usize = it.next().unwrap_or("1").trim().parse().unwrap_or(0);
                let grp = it.next().unwrap_or("").trim();
                match regex_list.get(idx.wrapping_sub(1)) {
                    Some(p) if grp.is_empty() => out.push_str(&format!("{{regex:{}}}", escape_literal(p))),
                    Some(p) => out.push_str(&format!("{{regex:{}|{}}}", escape_literal(p), escape_literal(grp))),
                    None => log::warn!("legacy custom uploader: RegexList has no entry {idx}"),
                }
            }
            (_, Some(a)) => out.push_str(&format!("{{{lname}:{}}}", esc_args(a))),
            (_, None) => out.push_str(&format!("{{{lname}}}")),
        }
        rest = &after[end + 1..];
    }
    out.push_str(&escape_literal(rest));
    out
}

/// `1`, `1,2` or `2,name`: a reference into the legacy `RegexList`.
fn is_regex_ref(a: &str) -> bool {
    let mut it = a.splitn(2, ',');
    let idx = it.next().unwrap_or("").trim();
    let grp = it.next().unwrap_or("").trim();
    !idx.is_empty() && idx.bytes().all(|b| b.is_ascii_digit()) && grp.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// True when `s` contains a modern function call such as `{json:…}` or `{response}`.
pub fn has_modern_syntax(s: &str) -> bool {
    let chars: Vec<char> = s.chars().collect();
    chars.iter().enumerate().any(|(i, &c)| c == '{' && (i == 0 || chars[i - 1] != '\\') && starts_function(&chars[i + 1..]))
}

/// True when `s` contains a legacy `$name…$` token that [`convert_legacy`] rewrites.
pub fn has_legacy_syntax(s: &str) -> bool {
    s.contains('$') && convert_legacy(s, &[]) != escape_literal(s)
}

// ---------------------------------------------------------------------------- ShareX compatibility

/// Places where `template` would behave differently in ShareX: each entry is the
/// offending snippet. Checks function names after `{`, backslashes before characters
/// other than `{ } | \`, and a bare `|` or `}` outside functions (ShareX stops there).
pub fn sharex_differences(template: &str) -> Vec<String> {
    let chars: Vec<char> = template.chars().collect();
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                match chars.get(i + 1) {
                    Some('{' | '}' | '|' | '\\') => {}
                    Some(c) => out.push(format!("\\{c}")),
                    None => out.push("\\".into()),
                }
                i += 2;
                continue;
            }
            '{' => {
                if starts_function(&chars[i + 1..]) {
                    depth += 1;
                } else {
                    let snippet: String = chars[i..].iter().take(16).collect();
                    out.push(snippet);
                    // Skip the literal brace group so its contents are not reported again.
                    if let Some(end) = matching_brace(&chars, i) {
                        i = end + 1;
                        continue;
                    }
                }
            }
            '}' if depth > 0 => depth -= 1,
            '}' | '|' if depth == 0 => out.push(chars[i].to_string()),
            _ => {}
        }
        i += 1;
    }
    out.dedup();
    out
}

// ---------------------------------------------------------------------------- JSON path

/// Evaluate a JSONPath (as Newtonsoft's `SelectToken`, which ShareX uses): `data.link`,
/// `$.files[0].url`, `['a.b']`, `[-1]`, `[*]`, `..url`, `[0,2]`, `[1:3]`,
/// `[?(@.type == 'image')]` and `[?(@.size > 10 && @.public)]`. The first match is used.
pub fn json_path(input: &str, path: &str) -> Result<String> {
    let v: Value = serde_json::from_str(input).map_err(|e| anyhow!("response is not JSON: {e}"))?;
    let found = json_select(&v, path, 0)?;
    let first = found.first().ok_or_else(|| anyhow!("JSON path {path:?} not found"))?;
    Ok(json_text(first))
}

/// Text of a JSON value as ShareX's `(string)JToken` gives it.
fn json_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        // .NET formats booleans as "True" / "False".
        Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        other => other.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Sel {
    Key(String),
    Index(i64),
    Wild,
    Union(Vec<Sel>),
    Slice(Option<i64>, Option<i64>, i64),
    Filter(String),
    /// `..`: the following selector applies to every descendant (and the node itself).
    Descend,
}

fn json_select<'v>(root: &'v Value, path: &str, depth: usize) -> Result<Vec<&'v Value>> {
    let sels = parse_json_path(path)?;
    let mut cur = vec![root];
    let mut descend = false;
    for sel in &sels {
        if *sel == Sel::Descend {
            descend = true;
            continue;
        }
        let ctx: Vec<&Value> = if descend {
            let mut all = Vec::new();
            for c in &cur {
                descendants(c, &mut all);
            }
            all
        } else {
            cur
        };
        descend = false;
        let mut next = Vec::new();
        for v in ctx {
            apply_sel(v, sel, &mut next, depth)?;
        }
        cur = next;
    }
    Ok(cur)
}

fn descendants<'v>(v: &'v Value, out: &mut Vec<&'v Value>) {
    if out.len() > MAX_JSON_MATCHES {
        return;
    }
    out.push(v);
    match v {
        Value::Object(m) => m.values().for_each(|c| descendants(c, out)),
        Value::Array(a) => a.iter().for_each(|c| descendants(c, out)),
        _ => {}
    }
}

fn apply_sel<'v>(v: &'v Value, sel: &Sel, out: &mut Vec<&'v Value>, depth: usize) -> Result<()> {
    match (sel, v) {
        (Sel::Key(k), Value::Object(m)) => out.extend(m.get(k)),
        (Sel::Index(i), Value::Array(a)) => {
            let idx = if *i < 0 { a.len() as i64 + i } else { *i };
            if idx >= 0 {
                out.extend(a.get(idx as usize));
            }
        }
        (Sel::Wild, Value::Object(m)) => out.extend(m.values()),
        (Sel::Wild, Value::Array(a)) => out.extend(a.iter()),
        (Sel::Union(items), _) => {
            for s in items {
                apply_sel(v, s, out, depth)?;
            }
        }
        (Sel::Slice(start, end, step), Value::Array(a)) => {
            let n = a.len() as i64;
            let norm = |x: i64| if x < 0 { (n + x).max(0) } else { x.min(n) };
            let step = if *step == 0 { 1 } else { *step };
            if step > 0 {
                let (s, e) = (norm(start.unwrap_or(0)), norm(end.unwrap_or(n)));
                let mut i = s;
                while i < e {
                    out.push(&a[i as usize]);
                    i = i.saturating_add(step);
                }
            } else {
                let s = start.map(norm).unwrap_or(n - 1).min(n - 1);
                let e = end.map(norm).unwrap_or(-1);
                let mut i = s;
                while i > e && i >= 0 {
                    out.push(&a[i as usize]);
                    i += step;
                }
            }
        }
        (Sel::Filter(expr), Value::Array(a)) => {
            for item in a {
                if filter_matches(item, expr, depth)? {
                    out.push(item);
                }
            }
        }
        (Sel::Filter(expr), Value::Object(m)) => {
            for item in m.values() {
                if filter_matches(item, expr, depth)? {
                    out.push(item);
                }
            }
        }
        _ => {}
    }
    if out.len() > MAX_JSON_MATCHES {
        bail!("JSON path matches too many values");
    }
    Ok(())
}

fn parse_json_path(path: &str) -> Result<Vec<Sel>> {
    let p = path.trim();
    let p = p.strip_prefix('$').unwrap_or(p);
    let chars: Vec<char> = p.chars().collect();
    let mut sels = Vec::new();
    let mut i = 0;
    let mut key = String::new();
    let flush = |key: &mut String, sels: &mut Vec<Sel>| {
        if !key.is_empty() {
            let k = std::mem::take(key);
            sels.push(if k == "*" { Sel::Wild } else { Sel::Key(k) });
        }
    };
    while i < chars.len() {
        match chars[i] {
            '.' => {
                flush(&mut key, &mut sels);
                if chars.get(i + 1) == Some(&'.') {
                    sels.push(Sel::Descend);
                    i += 1;
                }
                i += 1;
            }
            '[' => {
                flush(&mut key, &mut sels);
                let end = bracket_end(&chars, i).ok_or_else(|| anyhow!("unclosed '[' in JSON path"))?;
                let inner: String = chars[i + 1..end].iter().collect();
                sels.push(parse_bracket(inner.trim())?);
                i = end + 1;
            }
            c => {
                key.push(c);
                i += 1;
            }
        }
    }
    flush(&mut key, &mut sels);
    if sels.len() > 64 {
        bail!("JSON path too long");
    }
    Ok(sels)
}

/// The `]` closing the `[` at `open`, skipping quoted strings and nested brackets.
fn bracket_end(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0;
    let mut quote: Option<char> = None;
    let mut i = open;
    while i < chars.len() {
        let c = chars[i];
        match quote {
            Some(_) if c == '\\' => i += 1,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '\'' | '"' => quote = Some(c),
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    None
}

fn unquote(s: &str) -> Option<String> {
    let s = s.trim();
    let q = s.chars().next()?;
    if !(q == '\'' || q == '"') || s.len() < 2 || !s.ends_with(q) {
        return None;
    }
    let body = &s[1..s.len() - 1];
    let mut out = String::new();
    let mut it = body.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            if let Some(n) = it.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

fn parse_bracket(inner: &str) -> Result<Sel> {
    if inner == "*" {
        return Ok(Sel::Wild);
    }
    if let Some(f) = inner.strip_prefix('?') {
        let f = f.trim();
        let f = outer_parens(f).unwrap_or(f);
        return Ok(Sel::Filter(f.trim().to_string()));
    }
    let parts = split_top(inner, ',');
    if parts.len() > 1 {
        return Ok(Sel::Union(parts.iter().map(|p| parse_bracket(p.trim())).collect::<Result<_>>()?));
    }
    if let Some(k) = unquote(inner) {
        return Ok(Sel::Key(k));
    }
    if inner.contains(':') {
        let n: Vec<&str> = inner.split(':').collect();
        let num = |s: &str| -> Result<Option<i64>> {
            let s = s.trim();
            if s.is_empty() { Ok(None) } else { s.parse().map(Some).map_err(|_| anyhow!("bad JSON slice [{inner}]")) }
        };
        let step = match n.get(2) {
            Some(s) => num(s)?.unwrap_or(1),
            None => 1,
        };
        return Ok(Sel::Slice(num(n[0])?, num(n.get(1).copied().unwrap_or(""))?, step));
    }
    inner.parse().map(Sel::Index).map_err(|_| anyhow!("bad JSON index [{inner}]"))
}

/// Split on `sep` outside quotes and brackets/parentheses.
fn split_top(s: &str, sep: char) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in s.chars() {
        let last = parts.last_mut().expect("never empty");
        if let Some(q) = quote {
            last.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                last.push(c);
            }
            '(' | '[' => {
                depth += 1;
                last.push(c);
            }
            ')' | ']' => {
                depth -= 1;
                last.push(c);
            }
            c if c == sep && depth == 0 => parts.push(String::new()),
            c => last.push(c),
        }
    }
    parts
}

/// What is inside the parentheses around all of `s`: `(a) && (b)` has none.
fn outer_parens(s: &str) -> Option<&str> {
    let inner = s.strip_prefix('(')?.strip_suffix(')')?;
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in inner.chars() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    Some(inner)
}

/// Split on a two-character operator (`&&`, `||`) outside quotes and parentheses.
fn split_op(s: &str, op: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let chars: Vec<char> = s.chars().collect();
    let opc: Vec<char> = op.chars().collect();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let last = parts.last_mut().expect("never empty");
        if let Some(q) = quote {
            last.push(c);
            if c == '\\' {
                if let Some(n) = chars.get(i + 1) {
                    last.push(*n);
                    i += 1;
                }
            } else if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth == 0 && chars[i..].starts_with(&opc) {
            parts.push(String::new());
            i += opc.len();
            continue;
        }
        last.push(c);
        i += 1;
    }
    parts
}

/// A filter expression: `@.a == 'x'`, `@.n >= 2`, `@.flag`, `!@.flag`, `@.name =~ /^a/i`,
/// combined with `&&` / `||` and parentheses.
fn filter_matches(item: &Value, expr: &str, depth: usize) -> Result<bool> {
    if depth > MAX_FILTER_DEPTH {
        bail!("JSON path filter is nested too deeply");
    }
    let depth = depth + 1;
    let expr = expr.trim();
    let ors = split_op(expr, "||");
    if ors.len() > 1 {
        for o in ors {
            if filter_matches(item, &o, depth)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let ands = split_op(expr, "&&");
    if ands.len() > 1 {
        for a in ands {
            if !filter_matches(item, &a, depth)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if let Some(inner) = outer_parens(expr) {
        return filter_matches(item, inner, depth);
    }
    if let Some(neg) = expr.strip_prefix('!') {
        return Ok(!filter_matches(item, neg, depth)?);
    }
    for op in ["==", "!=", "<=", ">=", "=~", "<", ">"] {
        let parts = split_op(expr, op);
        if parts.len() == 2 {
            let left = operand(item, parts[0].trim(), depth)?;
            let right_s = parts[1].trim();
            if op == "=~" {
                let Some(Value::String(l)) = left else { return Ok(false) };
                let (pat, flags) = right_s.strip_prefix('/').and_then(|r| r.rsplit_once('/')).ok_or_else(|| anyhow!("bad regex in JSON filter"))?;
                let pat = if flags.contains('i') { format!("(?i){pat}") } else { pat.to_string() };
                return Ok(build_regex(&pat)?.is_match(&l).unwrap_or(false));
            }
            let right = operand(item, right_s, depth)?;
            return Ok(compare(left.as_ref(), right.as_ref(), op));
        }
    }
    // Existence test.
    Ok(operand(item, expr, depth)?.is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false))))
}

/// `@.path` / `@` → the item's value; a literal → its value; `None` when missing.
fn operand(item: &Value, s: &str, depth: usize) -> Result<Option<Value>> {
    if let Some(rest) = s.strip_prefix('@') {
        return Ok(json_select(item, rest, depth)?.first().map(|v| (*v).clone()));
    }
    if let Some(q) = unquote(s) {
        return Ok(Some(Value::String(q)));
    }
    serde_json::from_str(s).map(Some).map_err(|_| anyhow!("bad value {s:?} in JSON filter"))
}

fn compare(l: Option<&Value>, r: Option<&Value>, op: &str) -> bool {
    let (Some(l), Some(r)) = (l, r) else { return op == "!=" && l.is_some() != r.is_some() };
    let ord = match (l, r) {
        (Value::Number(a), Value::Number(b)) => a.as_f64().zip(b.as_f64()).and_then(|(a, b)| a.partial_cmp(&b)),
        (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
        // A number compared with its text form (`@.id == '5'`), as Newtonsoft does.
        (Value::Number(a), Value::String(b)) | (Value::String(b), Value::Number(a)) if matches!(op, "==" | "!=") => {
            return (a.to_string() == *b) == (op == "==");
        }
        _ => {
            return match op {
                "==" => l == r,
                "!=" => l != r,
                _ => false,
            };
        }
    };
    let Some(ord) = ord else { return false };
    use std::cmp::Ordering::*;
    match op {
        "==" => ord == Equal,
        "!=" => ord != Equal,
        "<" => ord == Less,
        "<=" => ord != Greater,
        ">" => ord == Greater,
        ">=" => ord != Less,
        _ => false,
    }
}

// ---------------------------------------------------------------------------- Regex

/// Whether `pattern` refers to a group by a number over 999 (`\1000`, `\k<1000>`, `\g1000`,
/// `(?1000)`, `(?(1000)…)`): fancy-regex takes memory for as many groups as that.
fn names_a_huge_group(pattern: &str) -> bool {
    let b = pattern.as_bytes();
    let number_at = |mut i: usize, skip: &[u8]| {
        while b.get(i).is_some_and(|c| skip.contains(c)) {
            i += 1;
        }
        b[i.min(b.len())..].iter().take_while(|c| c.is_ascii_digit()).skip_while(|c| **c == b'0').count() > 3
    };
    let mut i = 0;
    while i < b.len() {
        match (b[i], b.get(i + 1)) {
            (b'\\', Some(b'g' | b'k')) if number_at(i + 2, b"<'{+-=") => return true,
            (b'\\', _) if number_at(i + 1, b"") => return true,
            // What is escaped starts nothing.
            (b'\\', _) => i += 1,
            (b'(', Some(b'?')) if number_at(i + 2, b"(<'+-") && b.get(i + 2) != Some(&b'<') => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

/// A .NET-compatible regex (look-around and back-references included), bounded for
/// untrusted patterns.
fn build_regex(pattern: &str) -> Result<fancy_regex::Regex> {
    if names_a_huge_group(pattern) {
        bail!("invalid regex: a group number is too large");
    }
    fancy_regex::RegexBuilder::new(pattern)
        .backtrack_limit(REGEX_BACKTRACK_LIMIT)
        .delegate_size_limit(REGEX_SIZE_LIMIT)
        .delegate_dfa_size_limit(REGEX_SIZE_LIMIT)
        .max_prog_size(REGEX_PROGRAM_LIMIT)
        .build()
        .map_err(|e| anyhow!("invalid regex: {e}"))
}

fn regex_match(input: &str, pattern: &str, group: &str) -> Result<String> {
    let re = build_regex(pattern)?;
    let caps = re.captures(input).map_err(|e| anyhow!("regex failed: {e}"))?.ok_or_else(|| anyhow!("regex did not match the response"))?;
    let g = group.trim();
    let m = if g.is_empty() {
        caps.get(0)
    } else if let Ok(n) = g.parse::<usize>() {
        caps.get(n)
    } else {
        caps.name(g)
    };
    Ok(m.map(|m| m.as_str().to_string()).unwrap_or_default())
}

// ---------------------------------------------------------------------------- XML

#[derive(Debug, Default)]
struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    text: String,
    children: Vec<usize>,
}

fn parse_xml(input: &str) -> Result<Vec<Node>> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(input);
    // nodes[0] is a synthetic document root.
    let mut nodes = vec![Node::default()];
    let mut stack = vec![0usize];
    let open = |e: &quick_xml::events::BytesStart, nodes: &mut Vec<Node>, stack: &mut Vec<usize>| -> Result<usize> {
        if nodes.len() >= MAX_XML_NODES || stack.len() > 256 {
            bail!("XML response too large");
        }
        let name = local(e.name().as_ref());
        let attrs = e
            .attributes()
            .flatten()
            .map(|a| (local(a.key.as_ref()), a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|v| v.into_owned()).unwrap_or_default()))
            .collect();
        let id = nodes.len();
        nodes.push(Node { name, attrs, ..Default::default() });
        let parent = *stack.last().expect("root");
        nodes[parent].children.push(id);
        Ok(id)
    };
    loop {
        match reader.read_event().map_err(|e| anyhow!("invalid XML: {e}"))? {
            Event::Start(e) => {
                let id = open(&e, &mut nodes, &mut stack)?;
                stack.push(id);
            }
            Event::Empty(e) => {
                open(&e, &mut nodes, &mut stack)?;
            }
            Event::End(_) => {
                if stack.len() > 1 {
                    stack.pop();
                }
            }
            Event::Text(t) => {
                let top = *stack.last().expect("root");
                let txt = t.xml10_content().into_owned();
                let txt = quick_xml::escape::unescape(&txt).map(|c| c.into_owned()).unwrap_or(txt);
                nodes[top].text.push_str(&txt);
            }
            Event::GeneralRef(r) => {
                let top = *stack.last().expect("root");
                let ch = match &*r {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    _ => r.resolve_char_ref().ok().flatten(),
                };
                if let Some(c) = ch {
                    nodes[top].text.push(c);
                }
            }
            Event::CData(t) => {
                let top = *stack.last().expect("root");
                nodes[top].text.push_str(&t);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    // Trimmed once the whole text is in: trimming each piece would also drop the spaces
    // around an entity ("Tom &amp; Jerry").
    for n in &mut nodes {
        if n.text.trim().len() != n.text.len() {
            n.text = n.text.trim().to_string();
        }
    }
    Ok(nodes)
}

fn local(n: &str) -> String {
    n.rsplit(':').next().unwrap_or(n).to_string()
}

/// The XPath 1.0 subset used by custom uploaders: `/a/b/c`, `//c`, `a/*/c`, positions
/// `b[2]` and `b[last()]`, predicates `[@id]`, `[@id='x']`, `[name='x']`,
/// `[text()='x']`, `[local-name()='x']`, the final steps `@attr` / `text()`, and
/// `string(…)`. Namespace prefixes are ignored (elements match by local name).
pub fn xml_path(input: &str, path: &str) -> Result<String> {
    let nodes = parse_xml(input)?;
    let mut path = path.trim();
    if let Some(p) = path.strip_prefix("string(").and_then(|p| p.strip_suffix(')')) {
        path = p.trim();
    }
    let mut current: Vec<usize> = vec![0];
    let mut descendant = false;
    let mut rest = path;
    if let Some(r) = rest.strip_prefix("//") {
        descendant = true;
        rest = r;
    } else if let Some(r) = rest.strip_prefix('/') {
        rest = r;
    }
    for step in split_xpath(rest) {
        let step = step.trim();
        if step.is_empty() {
            descendant = true;
            continue;
        }
        if step == "." {
            continue;
        }
        if let Some(attr) = step.strip_prefix('@') {
            let ctx = if descendant { desc_or_self(&nodes, &current) } else { current.clone() };
            for n in ctx {
                if let Some((_, v)) = nodes[n].attrs.iter().find(|(k, _)| attr == "*" || k == attr) {
                    return Ok(v.clone());
                }
            }
            bail!("XML attribute {attr:?} not found");
        }
        if step == "text()" {
            break;
        }
        let (name, preds) = split_predicates(step)?;
        let parents = if descendant { desc_or_self(&nodes, &current) } else { current.clone() };
        descendant = false;
        let mut next = Vec::new();
        for p in parents {
            let mut group: Vec<usize> = nodes[p].children.iter().copied().filter(|&c| name == "*" || nodes[c].name == name).collect();
            for pred in &preds {
                group = apply_xml_predicate(&nodes, group, pred)?;
            }
            next.extend(group);
        }
        next.sort_unstable();
        next.dedup();
        if next.is_empty() {
            bail!("XML path {path:?} not found");
        }
        current = next;
    }
    let n = current.first().ok_or_else(|| anyhow!("XML path not found"))?;
    Ok(all_text(&nodes, *n))
}

/// Split an XPath on `/` outside predicates and quotes (`a/b[c='x/y']/d`).
fn split_xpath(s: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut depth = 0;
    let mut quote: Option<char> = None;
    for c in s.chars() {
        let last = parts.last_mut().expect("never empty");
        match (quote, c) {
            (Some(q), c) if c == q => {
                quote = None;
                last.push(c);
            }
            (Some(_), c) => last.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                last.push(c);
            }
            (None, '[') => {
                depth += 1;
                last.push(c);
            }
            (None, ']') => {
                depth -= 1;
                last.push(c);
            }
            (None, '/') if depth == 0 => parts.push(String::new()),
            (None, c) => last.push(c),
        }
    }
    parts
}

fn split_predicates(step: &str) -> Result<(String, Vec<String>)> {
    let Some(p) = step.find('[') else { return Ok((step.to_string(), vec![])) };
    let name = step[..p].trim().to_string();
    let chars: Vec<char> = step.chars().collect();
    let mut preds = Vec::new();
    let mut i = step[..p].chars().count();
    while i < chars.len() {
        if chars[i] != '[' {
            bail!("bad XML path step {step:?}");
        }
        let end = bracket_end(&chars, i).ok_or_else(|| anyhow!("unclosed '[' in XML path"))?;
        preds.push(chars[i + 1..end].iter().collect::<String>().trim().to_string());
        i = end + 1;
    }
    Ok((name, preds))
}

fn apply_xml_predicate(nodes: &[Node], group: Vec<usize>, pred: &str) -> Result<Vec<usize>> {
    if pred == "last()" {
        return Ok(group.last().copied().into_iter().collect());
    }
    if let Ok(n) = pred.parse::<usize>() {
        return Ok(group.get(n.wrapping_sub(1)).copied().into_iter().collect());
    }
    let (lhs, rhs) = match pred.split_once('=') {
        Some((l, r)) => (l.trim(), Some(unquote(r).ok_or_else(|| anyhow!("unsupported XML predicate [{pred}]"))?)),
        None => (pred, None),
    };
    let value_of = |n: usize| -> Option<String> {
        if let Some(a) = lhs.strip_prefix('@') {
            nodes[n].attrs.iter().find(|(k, _)| k == a).map(|(_, v)| v.clone())
        } else if lhs == "text()" || lhs == "." {
            Some(all_text(nodes, n))
        } else if lhs == "local-name()" || lhs == "name()" {
            Some(nodes[n].name.clone())
        } else if lhs.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.')) {
            nodes[n].children.iter().find(|&&c| nodes[c].name == lhs).map(|&c| all_text(nodes, c))
        } else {
            None
        }
    };
    if !(lhs.starts_with('@') || matches!(lhs, "text()" | "." | "local-name()" | "name()") || lhs.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))) {
        bail!("unsupported XML predicate [{pred}]");
    }
    Ok(group
        .into_iter()
        .filter(|&n| match (&rhs, value_of(n)) {
            (Some(want), Some(v)) => &v == want,
            (None, v) => v.is_some(),
            _ => false,
        })
        .collect())
}

/// Every node in `from` and all their descendants, in document order.
fn desc_or_self(nodes: &[Node], from: &[usize]) -> Vec<usize> {
    let mut out = Vec::new();
    for &f in from {
        let mut stack = vec![f];
        while let Some(n) = stack.pop() {
            out.push(n);
            stack.extend(nodes[n].children.iter().rev().copied());
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn all_text(nodes: &[Node], n: usize) -> String {
    let mut s = nodes[n].text.clone();
    for &c in &nodes[n].children {
        s.push_str(&all_text(nodes, c));
    }
    s
}

#[cfg(test)]
mod tests {
    #[test]
    fn filters_in_several_parentheses() {
        let doc = r#"{"files":[{"a":1,"b":2,"url":"x"},{"a":1,"b":3,"url":"y"}]}"#;
        assert_eq!(json_path(doc, "$.files[?(@.a == 1) && (@.b == 3)].url").unwrap(), "y");
        assert_eq!(json_path(doc, "$.files[?((@.b == 3) || (@.b == 4)) && @.a == 1].url").unwrap(), "y");
        assert_eq!(json_path(doc, "$.files[?(@.url == 'y)')].url").ok(), None);
        assert_eq!(json_path(doc, "$.files[?(@.b == 2)].url").unwrap(), "x");
    }

    #[test]
    fn xml_text_keeps_spaces_around_entities() {
        assert_eq!(xml_path("<r><t>Tom &amp; Jerry</t></r>", "/r/t").unwrap(), "Tom & Jerry");
        assert_eq!(xml_path("<r><t>  a &lt; b  </t></r>", "/r/t").unwrap(), "a < b");
    }

    use super::*;
    use std::sync::Mutex;

    fn ctx<'a>(resp: &'a str, headers: &'a [(String, String)]) -> Ctx<'a> {
        Ctx { response: Some(resp), response_url: Some("https://final.example/x"), headers, filename: Some("a b.png"), input: Some("hi \"there\""), ..Default::default() }
    }

    #[test]
    fn response_functions() {
        let h = vec![("Location".to_string(), "https://x/1".to_string()), ("X-Delete".to_string(), "https://x/d".to_string())];
        let c = ctx("plain-id\n", &h);
        assert_eq!(eval("https://x/{response}", &c).unwrap(), "https://x/plain-id\n");
        assert_eq!(eval("{responseurl}", &c).unwrap(), "https://final.example/x");
        assert_eq!(eval("{header:location}", &c).unwrap(), "https://x/1");
        assert_eq!(eval("{header:X-DELETE}", &c).unwrap(), "https://x/d");
        assert_eq!(eval("[{header:missing}]", &c).unwrap(), "[]");
        let pre = Ctx { response: None, ..c };
        assert!(eval("{response}", &pre).is_err());
    }

    #[test]
    fn filename_input_and_url_encoding() {
        let c = ctx("", &[]);
        assert_eq!(eval("{filename}|{input}", &c).unwrap(), "a b.png|hi \"there\"");
        let enc = Ctx { url_encode: true, ..c };
        assert_eq!(eval("https://x/{filename}?t={input}", &enc).unwrap(), "https://x/a%20b.png?t=hi%20%22there%22");
        // Like ShareX only {filename} and {input} are encoded: a function may yield a URL.
        assert_eq!(eval("{random:https://a.example}/u/{filename}", &enc).unwrap(), "https://a.example/u/a%20b.png");
        assert_eq!(eval("{base64:{filename}}", &enc).unwrap(), base64::engine::general_purpose::STANDARD.encode("a%20b.png"));
    }

    #[test]
    fn json_functions() {
        let r = r#"{"data":{"link":"https://i.example/x.png","n":3,"ok":true,"none":null},"files":[{"url":"u0","type":"text","size":5},{"url":"u1","type":"image","size":50}],"a.b":{"c":"dot"}}"#;
        let c = ctx(r, &[]);
        assert_eq!(eval("{json:data.link}", &c).unwrap(), "https://i.example/x.png");
        assert_eq!(eval("{json:$.data.n}", &c).unwrap(), "3");
        assert_eq!(eval("{json:data.ok}", &c).unwrap(), "True");
        assert_eq!(eval("[{json:data.none}]", &c).unwrap(), "[]");
        assert_eq!(eval("{json:files[1].url}", &c).unwrap(), "u1");
        assert_eq!(eval("{json:files[-1].url}", &c).unwrap(), "u1");
        assert_eq!(eval("{json:['a.b'].c}", &c).unwrap(), "dot");
        assert_eq!(eval("{json:$['data']['link']}", &c).unwrap(), "https://i.example/x.png");
        assert_eq!(eval("{json:files[*].url}", &c).unwrap(), "u0");
        assert_eq!(eval("{json:..link}", &c).unwrap(), "https://i.example/x.png");
        assert_eq!(eval("{json:files[1:].url}", &c).unwrap(), "u1");
        assert_eq!(eval("{json:files[1,0].url}", &c).unwrap(), "u1");
        assert_eq!(eval("{json:files[?(@.type == 'image')].url}", &c).unwrap(), "u1");
        assert_eq!(eval("{json:files[?(@.size > 10)].url}", &c).unwrap(), "u1");
        assert_eq!(eval("{json:files[?(@.size < 10 && @.type == \"text\")].url}", &c).unwrap(), "u0");
        assert_eq!(eval("{json:files[?(@.type == 'x' \\|\\| @.size >= 50)].url}", &c).unwrap(), "u1");
        assert_eq!(eval("{json:files[?(@.url =~ /^U1$/i)].type}", &c).unwrap(), "image");
        assert_eq!(eval("{json:files[?(@.type)].url}", &c).unwrap(), "u0");
        assert!(eval("{json:files[?(@.type == 'none')].url}", &c).is_err());
        // Objects come back as JSON (key order depends on serde_json's features).
        let obj: Value = serde_json::from_str(&eval("{json:data}", &c).unwrap()).unwrap();
        assert_eq!(obj, serde_json::json!({"link":"https://i.example/x.png","n":3,"none":null,"ok":true}));
        // Two-argument form: JSON from another function.
        assert_eq!(eval("{json:{\"k\":\"v\"}|k}", &c).unwrap(), "v");
        assert!(eval("{json:missing}", &c).is_err());
        assert!(eval("{json:k}", &ctx("not json", &[])).is_err());
    }

    #[test]
    fn hostile_json_paths_do_not_crash() {
        let v = r#"{"files":[{"a":1},{"a":2}]}"#;
        assert_eq!(json_path(v, &format!("files[1::{}].a", i64::MAX)).unwrap(), "2");
        assert_eq!(json_path(v, &format!("files[::{}].a", i64::MIN)).unwrap(), "2");
        // Nested deeper than any real filter: an error, not a stack overflow.
        for n in [100, 30_000] {
            assert!(json_path(v, &format!("files[?({}@.a)]", "!".repeat(n))).is_err());
            assert!(json_path(v, &format!("files[?({}@.a{})]", "(".repeat(n), ")".repeat(n))).is_err());
        }
        assert_eq!(json_path(v, "files[?(!(!(@.a == 1) && ((@.a))))].a").unwrap(), "1");
        // A union is limited while it is collected.
        let big = format!("[{}]", vec!["1"; 5000].join(","));
        assert!(json_path(&big, &format!("$[{}]", vec!["*"; 20_000].join(","))).is_err());
    }

    #[test]
    fn regex_functions() {
        let c = ctx("<a href=\"https://x/abc123\">id=abc123;</a>", &[]);
        assert_eq!(eval("{regex:id=(\\\\w+)}", &c).unwrap(), "id=abc123");
        assert_eq!(eval("https://x/{regex:id=(\\w+)|1}", &c).unwrap(), "https://x/abc123");
        assert_eq!(eval("{regex:id=(?<id>\\w+)|id}", &c).unwrap(), "abc123");
        // The documentation's look-around example (.NET regex features).
        assert_eq!(eval("{regex:(?<=href=\").+?(?=\")}", &c).unwrap(), "https://x/abc123");
        assert_eq!(eval("{regex:href=\"(?<url>.+?)\"|url}", &c).unwrap(), "https://x/abc123");
        // Back-reference.
        assert_eq!(eval("{regex:(\\w)\\1|0}", &ctx("abccd", &[])).unwrap(), "cc");
        // Three-argument form with an escaped pipe in the pattern.
        assert_eq!(eval("{regex:{filename}|(png\\|jpg)$|1}", &c).unwrap(), "png");
        assert!(eval("{regex:nomatch}", &c).is_err());
        assert!(eval("{regex:(a{1000}){1000}}", &c).is_err());
        // One that calls itself twice doubles at each level.
        assert!(eval("{regex:a\\g0?b\\g0?c}", &c).is_err());
    }

    /// Inputs that once took a minute, or all memory (the fuzz tests found them).
    #[test]
    fn found_expressions_end_at_once() {
        let t = std::time::Instant::now();
        let found = include_str!("../../../fuzz/found/json_path/regex-calls-itself");
        let (path, reply) = found.split_once('\0').unwrap();
        let _ = json_path(reply, path);
        let u = crate::sxcu::parse(include_str!("../../../fuzz/found/sxcu/regex-huge-group-number")).unwrap();
        for (_, field) in u.syntax_fields() {
            let _ = eval(field, &ctx("some reply", &[]));
        }
        assert!(t.elapsed() < std::time::Duration::from_secs(20));
    }

    #[test]
    fn huge_group_numbers_are_refused() {
        for p in [r"a\g0000000833410908362608184", r"(a)\99999999999", r"(a)\k<99999999999>", r"(a)\g<99999999999>", r"(a)\g'-99999999999'", "(?99999999999)", "(?(99999999999)a|b)", "(?+99999999999)"] {
            assert!(names_a_huge_group(p), "{p}");
            assert!(build_regex(p).is_err(), "{p}");
        }
        for p in [r"(a)\1", r"(a)\k<1>", r"(?<=12345)a", r"(?>12345)", r"\\12345", r"\(?12345", r"id=(\d+)12345", r"(?<n>12345)\k<n>", r"a{1,1000}"] {
            assert!(!names_a_huge_group(p), "{p}");
            assert!(build_regex(p).is_ok(), "{p}");
        }
    }

    #[test]
    fn random_select_base64() {
        let c = ctx("", &[]);
        let r = eval("{random:a|b|c}", &c).unwrap();
        assert!(["a", "b", "c"].contains(&r.as_str()));
        assert_eq!(eval("{select:first|second}", &c).unwrap(), "first");
        assert_eq!(eval("{select:|only}", &c).unwrap(), "only");
        assert_eq!(eval("{base64:user:pw}", &c).unwrap(), "dXNlcjpwdw==");
        assert_eq!(eval("{base64:}", &c).unwrap(), "");
    }

    #[test]
    fn interactive_functions() {
        let c = ctx("{\"msg\":\"done\"}", &[]);
        // Without dialogs: defaults, first choice; a prompt without default fails.
        assert!(eval("{prompt:Title}", &c).is_err());
        assert!(eval("{inputbox}", &c).is_err());
        assert_eq!(eval("{inputbox:Title|def}", &c).unwrap(), "def");
        assert_eq!(eval("{prompt:Title|}", &c).unwrap(), "");
        assert_eq!(eval("x{outputbox:Result|{json:msg}}y", &c).unwrap(), "xy");

        let seen = Mutex::new(Vec::new());
        let f = |i: Interaction| -> Option<String> {
            seen.lock().unwrap().push(i.clone());
            match i {
                Interaction::Input { default, .. } => Some(format!("typed-{default}")),
                Interaction::Select { choices } => choices.last().cloned(),
                Interaction::Output { .. } => None,
            }
        };
        let ic = Ctx { interact: Some(&f), ..c };
        assert_eq!(eval("{inputbox:Subdomain|i}.example", &ic).unwrap(), "typed-i.example");
        assert_eq!(eval("{inputbox}", &ic).unwrap(), "typed-");
        assert_eq!(eval("{select:eu|us}", &ic).unwrap(), "us");
        assert_eq!(eval("{outputbox:{json:msg}}", &ic).unwrap(), "");
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen[0], Interaction::Input { title: "Subdomain".into(), default: "i".into() });
        assert_eq!(seen[1], Interaction::Input { title: "Input".into(), default: String::new() });
        assert_eq!(seen[2], Interaction::Select { choices: vec!["eu".into(), "us".into()] });
        assert_eq!(seen[3], Interaction::Output { title: "Output".into(), text: "done".into() });

        let cancel = |_: Interaction| None;
        let cc = Ctx { interact: Some(&cancel), ..c };
        assert!(eval("{inputbox:T|d}", &cc).is_err());
        assert!(eval("{select:a|b}", &cc).is_err());
    }

    #[test]
    fn nesting_and_escaping() {
        let c = ctx(r#"{"k":"inner","inner":"deep"}"#, &[]);
        assert_eq!(eval("{json:{json:k}}", &c).unwrap(), "deep");
        assert_eq!(eval("\\{literal\\} \\| \\\\", &c).unwrap(), "{literal} | \\");
        assert_eq!(eval("{base64:a\\|b}", &c).unwrap(), base64::engine::general_purpose::STANDARD.encode("a|b"));
        assert!(eval("{json:k", &c).is_err());
        assert_eq!(eval("{\"a\":{\"b\":1}}", &c).unwrap(), "{\"a\":{\"b\":1}}");
        assert_eq!(eval("{nope}", &c).unwrap(), "{nope}");
        let deep = "{base64:".repeat(40) + &"}".repeat(40);
        assert!(eval(&deep, &c).is_err());
        assert_eq!(escape_literal("a{b}|c\\"), "a\\{b\\}\\|c\\\\");
        assert_eq!(eval(&escape_literal("a{json:x}|\\"), &c).unwrap(), "a{json:x}|\\");
    }

    #[test]
    fn xml_functions() {
        let x = r#"<?xml version="1.0"?><rsp stat="ok" xmlns:m="urn:m"><image id="a"><url>https://x/1.png</url><thumb size="s">https://x/t.png</thumb></image><image id="b"><url>https://x/2.png</url><m:del>https://x/d2</m:del></image></rsp>"#;
        let c = ctx(x, &[]);
        assert_eq!(eval("{xml:/rsp/image/url}", &c).unwrap(), "https://x/1.png");
        assert_eq!(eval("{xml://url}", &c).unwrap(), "https://x/1.png");
        assert_eq!(eval("{xml:/rsp/image[2]/url}", &c).unwrap(), "https://x/2.png");
        assert_eq!(eval("{xml://image[last()]/url}", &c).unwrap(), "https://x/2.png");
        assert_eq!(eval("{xml://image[@id='b']/url}", &c).unwrap(), "https://x/2.png");
        assert_eq!(eval("{xml://image[url=\"https://x/2.png\"]/@id}", &c).unwrap(), "b");
        assert_eq!(eval("{xml:/rsp/@stat}", &c).unwrap(), "ok");
        assert_eq!(eval("{xml://thumb/@size}", &c).unwrap(), "s");
        assert_eq!(eval("{xml://thumb/text()}", &c).unwrap(), "https://x/t.png");
        assert_eq!(eval("{xml://*[local-name()='del']}", &c).unwrap(), "https://x/d2");
        assert_eq!(eval("{xml:string(/rsp/image/url)}", &c).unwrap(), "https://x/1.png");
        // Positions apply per parent, as in XPath.
        assert_eq!(eval("{xml:/rsp/image/url[1]}", &c).unwrap(), "https://x/1.png");
        assert!(eval("{xml:/rsp/nothing}", &c).is_err());
    }

    #[test]
    fn syntax_detection() {
        assert!(has_modern_syntax("https://x/{json:data.id}"));
        assert!(has_modern_syntax("{response}"));
        assert!(!has_modern_syntax("\\{json:x} {\"a\":1} {nope}"));
        assert!(has_legacy_syntax("x/$json:a$"));
        assert!(!has_legacy_syntax("cost $5 and $6"));
        assert!(!has_legacy_syntax("{json:a}"));
    }

    #[test]
    fn sharex_difference_report() {
        assert!(sharex_differences("https://x/{json:files[0].url}").is_empty());
        assert!(sharex_differences("{regex:id=(\\\\w+)|1} \\{ok\\}").is_empty());
        assert_eq!(sharex_differences("{regex:id=(\\w+)|1}"), vec!["\\w"]);
        assert_eq!(sharex_differences("a|b"), vec!["|"]);
        assert_eq!(sharex_differences("{\"a\":1}"), vec!["{\"a\":1}"]);
        assert_eq!(sharex_differences("x}"), vec!["}"]);
    }

    #[test]
    fn legacy_conversion() {
        assert_eq!(convert_legacy("$json:data.link$", &[]), "{json:data.link}");
        assert_eq!(convert_legacy("$response$", &[]), "{response}");
        assert_eq!(convert_legacy("$header:Location$", &[]), "{header:Location}");
        assert_eq!(convert_legacy("cost $5 {x}", &[]), "cost $5 \\{x\\}");
        assert_eq!(convert_legacy("Basic $base64:u:p$", &[]), "Basic {base64:u:p}");
        // ShareX 12.4-13.7 style: inline pattern.
        assert_eq!(convert_legacy("$regex:id=(\\w+)|1$", &[]), "{regex:id=(\\w+)|1}");
        // Pre-12.4 style: an index into RegexList, inlined so the result is plain ShareX syntax.
        let list = vec!["id=(\\w+)".to_string(), "x(.)y|zzz".to_string()];
        let conv = convert_legacy("https://x/$regex:1,1$-$regex:2,1$-$regex:2$", &list);
        assert_eq!(conv, "https://x/{regex:id=(\\\\w+)|1}-{regex:x(.)y\\|zzz|1}-{regex:x(.)y\\|zzz}");
        let c = Ctx { response: Some("id=zz x9y"), ..Default::default() };
        assert_eq!(eval(&conv, &c).unwrap(), "https://x/zz-9-x9y");
        assert_eq!(convert_legacy("a$regex:9,1$b", &list), "ab");
    }
}
