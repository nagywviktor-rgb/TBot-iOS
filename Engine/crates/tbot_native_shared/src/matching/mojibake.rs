pub(super) fn truncated_prefix(s: &str) -> Option<String> {
    if !s.ends_with("..") || s.is_ascii() {
        return None;
    }
    let bytes: Vec<_> = s
        .chars()
        .map_while(|c| byte(c).or_else(|| u8::try_from(c).ok()))
        .collect();
    let prefix = match std::str::from_utf8(&bytes) {
        Ok(all) => all,
        Err(error) => std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?,
    };
    let non_latin = prefix
        .chars()
        .filter(|c| matches!(c, '\u{0400}'..='\u{04ff}' | '\u{3400}'..='\u{9fff}'));
    (non_latin.take(2).count() == 2).then(|| prefix.to_owned())
}
const MAP: &[(u32, u8)] = &[
    (0x20ac, 0x80),
    (0x201a, 0x82),
    (0x0192, 0x83),
    (0x201e, 0x84),
    (0x2026, 0x85),
    (0x2020, 0x86),
    (0x2021, 0x87),
    (0x02c6, 0x88),
    (0x2030, 0x89),
    (0x0160, 0x8a),
    (0x2039, 0x8b),
    (0x0152, 0x8c),
    (0x017d, 0x8e),
    (0x2018, 0x91),
    (0x2019, 0x92),
    (0x201c, 0x93),
    (0x201d, 0x94),
    (0x2022, 0x95),
    (0x2013, 0x96),
    (0x2014, 0x97),
    (0x02dc, 0x98),
    (0x2122, 0x99),
    (0x0161, 0x9a),
    (0x203a, 0x9b),
    (0x0153, 0x9c),
    (0x017e, 0x9e),
    (0x0178, 0x9f),
];
fn byte(c: char) -> Option<u8> {
    let n = c as u32;
    if n <= 0x7f || (0xa0..=0xff).contains(&n) || [0x81, 0x8d, 0x8f, 0x90, 0x9d].contains(&n) {
        Some(n as u8)
    } else {
        MAP.iter().find(|(k, _)| *k == n).map(|(_, b)| *b)
    }
}
fn looks(c: char) -> bool {
    let n = c as u32;
    (0xc0..=0xff).contains(&n) || (0x80..=0x9f).contains(&n) || MAP.iter().any(|(k, _)| *k == n)
}
pub fn repair(s: &str) -> String {
    let chars: Vec<_> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if !looks(chars[i]) {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let mut j = i;
        while j < chars.len() && byte(chars[j]).is_some() {
            j += 1
        }
        while j > i && (chars[j - 1] as u32) < 0x80 {
            j -= 1
        }
        if j - i >= 2 {
            let bytes: Vec<_> = chars[i..j].iter().map(|&c| byte(c).unwrap()).collect();
            if let Ok(decoded) = String::from_utf8(bytes) {
                if !decoded.is_empty()
                    && !decoded.contains('\u{fffd}')
                    && decoded
                        .chars()
                        .any(|c| matches!(c,'\u{0400}'..='\u{04ff}'|'\u{3400}'..='\u{9fff}'))
                    && decoded != chars[i..j].iter().collect::<String>()
                {
                    out.push_str(&decoded);
                    i = j;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1
    }
    out
}
