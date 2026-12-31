//! Conservative spelling alternatives shared by FTS retrieval and final matching.
//! These only introduce candidates. Type, year and sequel checks still run.
use serde_json::{json, Value};
use std::borrow::Cow;
use unicode_normalization::UnicodeNormalization;

const PARTS: [[&str; 3]; 10] = [
    ["1", "one", "i"],
    ["2", "two", "ii"],
    ["3", "three", "iii"],
    ["4", "four", "iv"],
    ["5", "five", "v"],
    ["6", "six", "vi"],
    ["7", "seven", "vii"],
    ["8", "eight", "viii"],
    ["9", "nine", "ix"],
    ["10", "ten", "x"],
];

pub(super) fn number(word: &str) -> Option<u8> {
    PARTS
        .iter()
        .position(|forms| forms.iter().any(|s| s.eq_ignore_ascii_case(word)))
        .map(|n| n as u8 + 1)
        .or_else(|| word.parse::<u8>().ok().filter(|n| (1..=99).contains(n)))
}

// Prefer the actual region-specific titles when available. This offline fallback
// is intentionally limited to common unambiguous pairs and never rewrites a file.
const HAN:&str="与與 样樣 寻尋 优優 无無 间間 爱愛 乐樂 国國 联聯 争爭 战戰 记記 复復 龙龍 凤鳳 飞飛 梦夢 环環 动動 画畫 头頭 转轉 传傳 说說 风風 云雲 门門 东東 陈陳 队隊 长長 车車 书書 见見 听聽 过過 来來 归歸 还還 进進 时時 终終 结結 术術 话話 义義 围圍 阳陽 阴陰 丽麗 宁寧 灵靈 觉覺 鱼魚 启啟 变變 乡鄉 体體 侠俠 红紅 蓝藍 绿綠 黄黃 岁歲 师師 绝絕 华華 场場 电電 脑腦 们們 际際 现現 声聲 爷爺 妈媽 亲親 毕畢 导導 丛叢 惊驚 号號 异異 宝寶 宫宮 骑騎 韩韓 剑劍 执執 击擊 钢鋼 奥奧 亿億 罗羅 隐隱 远遠 双雙 关關 谍諜 诞誕 产產 兰蘭 陆陸 机機 纪紀 语語 诗詩 这這 让讓 从從 伦倫 赛賽 圣聖 诡詭 开開 险險 静靜 杨楊 实實 线線 续續 丝絲 驾駕 识識 证證 简簡 约約 边邊 愿願 旧舊 费費 预預 敌敵 轻輕 数數 滚滾 颜顏 误誤 杀殺 热熱 单單 恋戀 带帶 经經 赌賭 习習 题題 观觀 级級 录錄 败敗 历歷 压壓 该該 维維 贫貧 纸紙 营營 铁鐵 灾災 势勢 马馬 选選 尔爾 独獨 龟龜 错錯 难難 乱亂 诺諾 剧劇 极極 计計 态態 码碼 帮幫 岛島 壮壯 网網 广廣 随隨";
fn scripts(s: &str) -> [String; 2] {
    use std::collections::HashMap;
    static TABLE: std::sync::OnceLock<HashMap<char, [char; 2]>> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut map = HashMap::new();
        for pair in HAN.split_whitespace() {
            let mut it = pair.chars();
            let forms = [it.next().unwrap(), it.next().unwrap()];
            for c in forms {
                map.insert(c, forms);
            }
        }
        map
    });
    [0, 1].map(|i| {
        s.chars()
            .map(|c| table.get(&c).map_or(c, |p| p[i]))
            .collect()
    })
}

pub fn title_variants(title: &str) -> Vec<String> {
    let raw = title.nfkc().collect::<String>();
    let mut out = Vec::new();
    let mut add = |value: String| {
        if !value.is_empty() && value != title && !out.contains(&value) {
            out.push(value);
        }
    };
    if !raw.is_ascii() && raw.chars().any(|c| matches!(c, '一'..='鿿')) {
        for alias in scripts(&raw) {
            add(alias);
        }
    }
    let words = raw
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>();
    if words.len() >= 2 {
        // Join separated initials in stylized titles, never arbitrary phrases.
        if words
            .iter()
            .all(|word| word.bytes().all(|c| c.is_ascii_alphabetic()))
            && words.iter().any(|word| word.len() == 1)
            && raw.contains(['·', '-', '.'])
            && words.concat().len() >= 3
        {
            add(words.concat());
        }
        // Small cardinal numbers used as title words. Avoid "one", "I", years and release tags.
        const COUNT: [&str; 19] = [
            "two",
            "three",
            "four",
            "five",
            "six",
            "seven",
            "eight",
            "nine",
            "ten",
            "eleven",
            "twelve",
            "thirteen",
            "fourteen",
            "fifteen",
            "sixteen",
            "seventeen",
            "eighteen",
            "nineteen",
            "twenty",
        ];
        if let Ok(n @ 2..=20) = words[0].parse::<usize>() {
            add(format!("{} {}", COUNT[n - 2], words[1..].join(" ")));
        } else if let Some(n) = COUNT.iter().position(|s| s.eq_ignore_ascii_case(words[0])) {
            add(format!("{} {}", n + 2, words[1..].join(" ")));
        }
        let rest = words[1..].join(" ");
        if matches!(words[0].to_ascii_lowercase().as_str(), "the" | "an" | "a")
            && rest.chars().filter(|c| c.is_alphabetic()).count() >= 3
        {
            add(rest);
        }
        for i in 1..words.len() {
            let labeled = matches!(
                words[i - 1].to_ascii_lowercase().as_str(),
                "part" | "chapter" | "episode" | "volume" | "vol"
            );
            if !labeled && (i + 1 != words.len() || !matches!(number(words[i]), Some(2..=10))) {
                continue;
            }
            if let Some(group) = PARTS
                .iter()
                .find(|g| g.iter().any(|v| v.eq_ignore_ascii_case(words[i])))
            {
                for spelling in group {
                    let mut other = words.clone();
                    other[i] = spelling;
                    add(other.join(" "));
                }
                break;
            }
        }
    }
    out
}

pub(super) fn with_aliases(opts: &Value) -> Cow<'_, Value> {
    let pick = &opts["exactPickMeta"];
    let Some(title) = pick["title"].as_str() else {
        return Cow::Borrowed(opts);
    };
    let mut new = title_variants(title);
    if let Some(translation) = opts["translation"]["translated"].as_str() {
        new.extend(title_variants(translation));
    }
    let known = pick["aliases"].as_array();
    new.retain(|name| !known.is_some_and(|list| list.iter().any(|item| item == name)));
    if new.is_empty() {
        return Cow::Borrowed(opts);
    }
    let mut out = opts.clone();
    let mut aliases = known.cloned().unwrap_or_default();
    aliases.extend(new.into_iter().map(Value::String));
    // A shortened title such as "Signal" can also be another film in
    // the same year. Preserve that distinction from supplied aliases.
    let words: Vec<_> = title.split_whitespace().collect();
    if words.len() == 2
        && ["a", "an", "the"]
            .iter()
            .any(|a| words[0].eq_ignore_ascii_case(a))
        && words[1].bytes().all(|c| c.is_ascii_alphabetic())
        && !known.is_some_and(|list| {
            list.iter()
                .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(words[1])))
        })
    {
        out["_shortenedArticle"] = json!(words[1].to_ascii_lowercase());
    }
    out["exactPickMeta"]["aliases"] = json!(aliases);
    if out["_canonicalPick"].is_object() {
        out["_canonicalPick"]["aliases"] = out["exactPickMeta"]["aliases"].clone();
    }
    Cow::Owned(out)
}
