use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

type Compiled = HashMap<String, Arc<fancy_regex::Regex>>;
const COMPILED_LIMIT: usize = 20_000;
thread_local! {static LOCAL:std::cell::RefCell<[Compiled;2]>=std::cell::RefCell::new(Default::default());}
pub fn rx(p: &str, i: bool) -> Arc<fancy_regex::Regex> {
    if let Some(r) = LOCAL.with(|c| c.borrow()[usize::from(i)].get(p).cloned()) {
        return r;
    }
    let r = shared_rx(p, i);
    LOCAL.with(|c| {
        let mut c = c.borrow_mut();
        if c[0].len() + c[1].len() >= COMPILED_LIMIT {
            c[0].clear();
            c[1].clear()
        }
        c[usize::from(i)].insert(p.to_owned(), r.clone());
    });
    r
}
fn translated(p: &str, i: bool, boundary: &str) -> String {
    let p = js_dots(p);
    let p = if i { casefold(&p) } else { p };
    p.replace(r"\b",boundary).replace(r"\d","[0-9]").replace(r"\w","[a-zA-Z0-9_]").replace(r"\W","[^a-zA-Z0-9_]").replace(r"\s",r"[\x09-\x0d \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}]").replace(r"\S",r"[^\x09-\x0d \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}]")
}
fn shared_rx(p: &str, i: bool) -> Arc<fancy_regex::Regex> {
    static CACHE: OnceLock<Mutex<[Compiled; 2]>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(r) = cache.lock().unwrap_or_else(|e| e.into_inner())[usize::from(i)].get(p) {
        return r.clone();
    }
    let key = p;
    let p = translated(
        p,
        i,
        r"(?:(?<=[a-zA-Z0-9_])(?![a-zA-Z0-9_])|(?<![a-zA-Z0-9_])(?=[a-zA-Z0-9_]))",
    );

    let r = Arc::new(
        fancy_regex::Regex::new(&p).unwrap_or_else(|e| panic!("invalid frozen pattern {p}: {e}")),
    );
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    if cache[0].len() + cache[1].len() >= COMPILED_LIMIT {
        cache[0].clear();
        cache[1].clear()
    }
    cache[usize::from(i)].insert(key.to_owned(), r.clone());
    r
}
#[derive(Clone)]
enum Engine {
    Fast(Arc<regex::Regex>),
    Fancy(Arc<fancy_regex::Regex>),
}
type Engines = HashMap<String, Engine>;
thread_local! {static ENGINES:std::cell::RefCell<[Engines;2]>=std::cell::RefCell::new(Default::default());}
fn engine(p: &str, i: bool) -> Engine {
    if let Some(e) = ENGINES.with(|c| c.borrow()[usize::from(i)].get(p).cloned()) {
        return e;
    }
    let e = shared_engine(p, i);
    ENGINES.with(|c| {
        let mut c = c.borrow_mut();
        if c[0].len() + c[1].len() >= COMPILED_LIMIT {
            c[0].clear();
            c[1].clear()
        }
        c[usize::from(i)].insert(p.to_owned(), e.clone());
    });
    e
}
fn shared_engine(p: &str, i: bool) -> Engine {
    static CACHE: OnceLock<Mutex<[Engines; 2]>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(e) = cache.lock().unwrap_or_else(|e| e.into_inner())[usize::from(i)].get(p) {
        return e.clone();
    }

    let fast = if boundary_only(p) {
        regex::Regex::new(&translated(p, i, r"(?-u:\b)")).ok()
    } else {
        None
    };
    let e = match fast {
        Some(r) => Engine::Fast(Arc::new(r)),
        None => Engine::Fancy(rx(p, i)),
    };
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    if cache[0].len() + cache[1].len() >= COMPILED_LIMIT {
        cache[0].clear();
        cache[1].clear()
    }
    cache[usize::from(i)].insert(p.to_owned(), e.clone());
    e
}
fn boundary_only(p: &str) -> bool {
    const OTHER: [&str; 32] = [
        "(?=", "(?!", "(?<=", "(?<!", "(?>", "(?(", "(?#", "++", "*+", "?+", "}+", r"\B", r"\k",
        r"\K", r"\G", r"\A", r"\z", r"\Z", r"\h", r"\H", r"\e", r"\R", r"\X", r"\N", r"\O", r"\y",
        r"\Y", r"\c", r"\<", r"\>", r"\0", r"[\b",
    ];
    p.contains(r"\b")
        && !OTHER.iter().any(|m| p.contains(m))
        && !(1..=9).any(|n| p.contains(&format!(r"\{n}")))
}
#[inline]
fn checked<T: PartialEq + std::fmt::Debug>(
    p: &str,
    s: &str,
    got: T,
    fancy: impl FnOnce() -> T,
) -> T {
    if super::cross_checking() {
        assert_eq!(got, fancy(), "the two engines differ for {p:?} on {s:?}")
    }
    got
}
fn groups<'a>(n: usize, get: impl Fn(usize) -> Option<&'a str>) -> Vec<String> {
    (0..n)
        .map(|k| get(k).unwrap_or_default().to_owned())
        .collect()
}
fn fancy_test(r: &fancy_regex::Regex, s: &str) -> bool {
    r.is_match(s).expect("matching regex")
}
fn fancy_sub(r: &fancy_regex::Regex, s: &str, to: &str) -> String {
    r.replace_all(s, to).into_owned()
}
fn fancy_one(r: &fancy_regex::Regex, s: &str, to: &str) -> String {
    r.replace(s, to).into_owned()
}
fn fancy_cap(r: &fancy_regex::Regex, s: &str) -> Option<Vec<String>> {
    r.captures(s)
        .expect("matching captures")
        .map(|c| groups(c.len(), |k| c.get(k).map(|m| m.as_str())))
}
fn fancy_matches(r: &fancy_regex::Regex, s: &str) -> Vec<String> {
    r.find_iter(s)
        .map(|m| m.expect("matching iterator").as_str().to_owned())
        .collect()
}
fn fancy_split(r: &fancy_regex::Regex, s: &str) -> Vec<String> {
    r.split(s)
        .map(|v| v.expect("matching split").to_owned())
        .collect()
}
pub fn test(p: &str, s: &str, i: bool) -> bool {
    match engine(p, i) {
        Engine::Fast(r) => checked(p, s, r.is_match(s), || fancy_test(&rx(p, i), s)),
        Engine::Fancy(r) => fancy_test(&r, s),
    }
}
pub fn sub(p: &str, s: &str, to: &str, i: bool) -> String {
    match engine(p, i) {
        Engine::Fast(r) if !to.contains('$') => checked(
            p,
            s,
            r.replace_all(s, regex::NoExpand(to)).into_owned(),
            || fancy_sub(&rx(p, i), s, to),
        ),
        Engine::Fast(_) => fancy_sub(&rx(p, i), s, to),
        Engine::Fancy(r) => fancy_sub(&r, s, to),
    }
}
pub fn one(p: &str, s: &str, to: &str, i: bool) -> String {
    match engine(p, i) {
        Engine::Fast(r) if !to.contains('$') => {
            checked(p, s, r.replace(s, regex::NoExpand(to)).into_owned(), || {
                fancy_one(&rx(p, i), s, to)
            })
        }
        Engine::Fast(_) => fancy_one(&rx(p, i), s, to),
        Engine::Fancy(r) => fancy_one(&r, s, to),
    }
}
pub fn cap(p: &str, s: &str, i: bool) -> Option<Vec<String>> {
    match engine(p, i) {
        Engine::Fast(r) => checked(
            p,
            s,
            r.captures(s)
                .map(|c| groups(c.len(), |k| c.get(k).map(|m| m.as_str()))),
            || fancy_cap(&rx(p, i), s),
        ),
        Engine::Fancy(r) => fancy_cap(&r, s),
    }
}
pub fn matches(p: &str, s: &str, i: bool) -> Vec<String> {
    match engine(p, i) {
        Engine::Fast(r) => checked(
            p,
            s,
            r.find_iter(s).map(|m| m.as_str().to_owned()).collect(),
            || fancy_matches(&rx(p, i), s),
        ),
        Engine::Fancy(r) => fancy_matches(&r, s),
    }
}
pub fn split(p: &str, s: &str, i: bool) -> Vec<String> {
    match engine(p, i) {
        Engine::Fast(r) => checked(p, s, r.split(s).map(str::to_owned).collect(), || {
            fancy_split(&rx(p, i), s)
        }),
        Engine::Fancy(r) => fancy_split(&r, s),
    }
}
fn canonical_unit(c: char) -> char {
    if (c as u32) > 0xffff {
        return c;
    }
    let mut u = c.to_uppercase();
    let first = u.next().unwrap();
    if u.next().is_some() || first.len_utf16() != 1 || (!c.is_ascii() && first.is_ascii()) {
        c
    } else {
        first
    }
}
fn folded_units(c: char) -> Vec<char> {
    if c.is_ascii_alphabetic() {
        return vec![c.to_ascii_uppercase(), c.to_ascii_lowercase()];
    }
    if (c as u32) > 0xffff {
        return vec![c];
    }
    static CLASSES: OnceLock<HashMap<char, Vec<char>>> = OnceLock::new();
    let m = CLASSES.get_or_init(|| {
        let mut m: HashMap<char, Vec<char>> = HashMap::new();
        for n in 0x80..=0xffff {
            if let Some(c) = char::from_u32(n) {
                let k = canonical_unit(c);
                if k != c {
                    let g = m.entry(k).or_insert_with(|| vec![k]);
                    if !g.contains(&c) {
                        g.push(c)
                    }
                }
            }
        }
        m
    });
    m.get(&canonical_unit(c))
        .cloned()
        .unwrap_or_else(|| vec![c])
}
fn emit_folded(out: &mut String, c: char, class: bool) {
    let u = folded_units(c);
    if u.len() == 1 {
        out.push(c)
    } else {
        if !class {
            out.push('[')
        }
        for c in u {
            out.push(c)
        }
        if !class {
            out.push(']')
        }
    }
}
fn decode_caseable_escapes(p: &str) -> String {
    let c: Vec<_> = p.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '\\' && i + 1 < c.len() {
            let n = match c[i + 1] {
                'u' => 4,
                'x' => 2,
                _ => 0,
            };
            if n > 0
                && i + 2 + n <= c.len()
                && c[i + 2..i + 2 + n].iter().all(|c| c.is_ascii_hexdigit())
            {
                let h: String = c[i + 2..i + 2 + n].iter().collect();
                if let Some(v) = u32::from_str_radix(&h, 16).ok().and_then(char::from_u32) {
                    if v.is_alphabetic() || folded_units(v).len() > 1 {
                        out.push(v);
                        i += n + 2;
                        continue;
                    }
                }
            }
            out.push(c[i]);
            out.push(c[i + 1]);
            i += 2;
            continue;
        }
        out.push(c[i]);
        i += 1
    }
    out
}
fn casefold(p: &str) -> String {
    let p = decode_caseable_escapes(p);
    let c: Vec<_> = p.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let mut class = false;
    while i < c.len() {
        let x = c[i];
        if x == '\\' {
            if i + 1 < c.len() {
                let k = c[i + 1];
                let n = if k == 'u' {
                    4
                } else if k == 'x' {
                    2
                } else {
                    0
                };
                if n > 0
                    && i + 2 + n <= c.len()
                    && c[i + 2..i + 2 + n].iter().all(|c| c.is_ascii_hexdigit())
                {
                    let h: String = c[i + 2..i + 2 + n].iter().collect();
                    if let Some(v) = u32::from_str_radix(&h, 16).ok().and_then(char::from_u32) {
                        if folded_units(v).len() > 1 {
                            emit_folded(&mut out, v, class);
                            i += 2 + n;
                            continue;
                        }
                    }
                    for v in &c[i..i + 2 + n] {
                        out.push(*v)
                    }
                    i += 2 + n;
                    continue;
                }
            }
            out.push(x);
            i += 1;
            if i < c.len() {
                let k = c[i];
                out.push(k);
                i += 1;
                if (k == 'p' || k == 'P' || k == 'x') && i < c.len() && c[i] == '{' {
                    while i < c.len() {
                        let v = c[i];
                        out.push(v);
                        i += 1;
                        if v == '}' {
                            break;
                        }
                    }
                }
            }
            continue;
        }
        if x == '[' {
            class = true;
            out.push(x);
            i += 1;
            continue;
        }
        if x == ']' {
            class = false;
            out.push(x);
            i += 1;
            continue;
        }
        if class
            && i + 2 < c.len()
            && c[i + 1] == '-'
            && c[i + 2] != ']'
            && c[i + 2] != '\\'
            && x <= c[i + 2]
        {
            let e = c[i + 2];
            out.push(x);
            out.push('-');
            out.push(e);
            for n in x as u32..=std::cmp::min(e as u32, 0xffff) {
                if let Some(v) = char::from_u32(n) {
                    for f in folded_units(v) {
                        if f < x || f > e {
                            out.push(f)
                        }
                    }
                }
            }
            i += 3;
            continue;
        }
        if x.is_alphabetic() || (x as u32) >= 0x80 {
            emit_folded(&mut out, x, class)
        } else {
            out.push(x)
        }
        i += 1
    }
    out
}
fn js_dots(p: &str) -> String {
    let mut out = String::new();
    let mut esc = false;
    let mut class = false;
    for c in p.chars() {
        if esc {
            out.push(c);
            esc = false;
            continue;
        }
        if c == '\\' {
            out.push(c);
            esc = true;
            continue;
        }
        if c == '[' {
            class = true
        }
        if c == ']' {
            class = false
        }
        if c == '.' && !class {
            out.push_str(r"[^\r\n\u2028\u2029]")
        } else {
            out.push(c)
        }
    }
    out
}
