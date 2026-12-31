//! Offline public dispatch tests. No provider or account access.
use serde_json::{json, Value};
use tbot_native_shared::dispatch;

fn call(name: &str, args: &[Value]) -> Value {
    dispatch(name, args).unwrap().unwrap()
}
fn pick(q: &str, year: u32, kind: &str) -> Value {
    json!({"exactPickMeta":{"id":987,"title":q,"mediaType":kind,"year":year.to_string(),"aliases":[]},
        "query":q,"lessCertain":true})
}
fn row(title: &str, id: u64, source: &str) -> Value {
    let hash = format!("{id:040x}");
    json!({"title":title,"id":id,"source":source,"size_bytes":2_000_000_000,
        "info_hash":hash,"magnet_link":format!("magnet:?xt=urn:btih:{hash}")})
}
fn relevant(input: &Value, opts: &Value) -> Value {
    call("stack-filter.relevantItems", &[input.clone(), opts.clone()])
}

#[test]
fn chinese_season_grammar_does_not_invent_numbers() {
    let ordinary =
        "一 二 三 四 五 六 七 八 九 十 十一 十二 十三 十四 十五 十六 十七 十八 十九 二十";
    for (i, label) in ordinary.split_whitespace().enumerate() {
        let title = format!("测试.第{label}季");
        assert_eq!(
            call("filter-tv.statedSeason", &[json!(title)]).as_f64(),
            Some((i + 1) as f64),
            "{title}"
        );
    }
    for (s, n) in [
        ("第二十一季", 21),
        ("第九十九季", 99),
        ("第１２季", 12),
        ("第两季", 2),
        ("第兩季", 2),
        ("第一百零一季", 101),
        ("第二百三十四季", 234),
        ("S02E03", 2),
        ("12x04", 12),
        ("剧.第十二季第3集", 12),
        ("S00E01", 0),
        ("第零季", 0),
        ("第十一到十二季", 0),
        ("第十一季至第十二季", 0),
        ("S02-S04", 0),
        ("S02E01 S03E01", 0),
        ("S02E01 第三季", 0),
        ("S02E01 第二季", 2),
        ("第十十季", 0),
        ("第十一二季", 0),
        ("第百季", 0),
        ("第一百二季", 0),
        ("第十二集", 0),
    ] {
        assert_eq!(
            call("filter-tv.statedSeason", &[json!(s)]).as_f64(),
            Some(n as f64),
            "{s}"
        );
    }
}

#[test]
fn known_tv_seasons_are_a_confidence_signal_never_a_hard_cutoff() {
    let mut opts = pick("Severance", 2022, "tv");
    opts["exactPickMeta"]["seasonCount"] = json!(2);
    let input = json!([
        row("Severance.S09E01.2160p.WEB-DL", 1, "Knaben"),
        row("Severance.S02E01.2160p.WEB-DL", 2, "BT4G")
    ]);
    for translation in [
        Value::Null,
        json!({"original":"Severance","translated":"人生切割术","source":"tmdb"}),
    ] {
        opts["translation"] = translation;
        let results = relevant(&input, &opts);
        assert_eq!(results[0]["id"], 1, "{results}");
        assert_eq!(
            results[0]["uncertainty_reason"],
            "season_outside_known_range"
        );
        assert_eq!(results[0]["less_certain"], true);
        assert_eq!(results[1]["id"], 2);
        assert_ne!(results[1]["less_certain"], true);
        let explain = call(
            "stack-filter.explainSmartFilter",
            &[input.clone(), opts.clone()],
        );
        assert_eq!(explain["kept"][0]["verdict"], "less_certain");
        assert_eq!(
            explain["kept"][0]["reason"],
            results[0]["uncertainty_reason"]
        );
    }
    for (key, value) in [
        ("seasonCount", json!(9)),
        ("seasonCountTrusted", json!(false)),
        ("seasonCount", Value::Null),
        ("id", Value::Null),
        ("seasons", json!([{"number":9}])),
    ] {
        let mut other = opts.clone();
        other["exactPickMeta"][key] = value;
        let res = relevant(&input, &other);
        assert_eq!(res[0]["id"], 1);
        assert_ne!(res[0]["less_certain"], true, "{key}");
    }
}

#[test]
fn no_alias_recovery_requires_a_title_connection() {
    for (media, unrelated, direct) in [
        (
            "tv",
            "Racing.Lanterns.S01E01.1080p.WEB-DL",
            "Winter.Meadow.S01E01.1080p.WEB-DL",
        ),
        (
            "movie",
            "Racing.Lanterns.2021.1080p.WEB-DL",
            "Winter.Meadow.2021.1080p.WEB-DL",
        ),
    ] {
        let mut opts = pick("Winter Meadow", 2021, media);
        for translation in [
            Value::Null,
            json!({"original":"Winter Meadow","translated":"冬天草地","source":"tmdb"}),
        ] {
            opts["translation"] = translation;
            let result = relevant(
                &json!([row(unrelated, 1, "SeedHub"), row(direct, 2, "BT4G")]),
                &opts,
            );
            assert_eq!(result.as_array().unwrap().len(), 1, "{result}");
            assert_eq!(result[0]["id"], 2);
            assert_eq!(
                call(
                    "stack-filter.listingCardBelongs",
                    &[json!(unrelated), opts.clone()]
                ),
                false
            );
        }
    }
}

#[test]
fn distinguish_the_feature_from_an_attachment_only_package() {
    let mut failures = vec![];
    for (q, y, release, valid) in [
        (
            "Dune",
            2021,
            "Dune.2021.1080p.BluRay.Extras.Only.mkv",
            false,
        ),
        ("Dune", 2021, "Dune.2021.PS5.Game.ISO", false),
        ("Dune", 2021, "Dune.1984.1080p.BluRay.mkv", false),
        (
            "The Menu",
            2022,
            "The.Menu.2022.Spanish.Subs.Only.zip",
            false,
        ),
        (
            "The Menu",
            2022,
            "The.Menu.2022.1080p.English.Subs.mkv",
            true,
        ),
        (
            "The Menu",
            2022,
            "The.Menu.2022.1080p.English.Subs.Only.mkv",
            true,
        ),
        (
            "The Menu",
            2022,
            "The.Menu.2022.1080p.English.Subs.Only.zip",
            false,
        ),
        ("The Menu", 2022, "The.Menu.2022.Subpack.7z", false),
        (
            "The Menu",
            2022,
            "The.Menu.2022.German.Audio.EN.Subtitles.Only.mkv",
            true,
        ),
        ("The Menu", 2022, "The.Menu.2022.Scene.Pack.mkv", false),
        ("The Menu", 2022, "The.Menu.2022.Outtakes.mkv", false),
        (
            "Subtitles Only",
            2007,
            "Subtitles.Only.2007.1080p.mkv",
            true,
        ),
        ("森林", 2023, "森林.2023.正片.含花絮.4K.mkv", true),
        ("森林", 2023, "森林.2023.花絮.正片.合集.mkv", true),
        ("森林", 2023, "森林.2023.花絮合集.mkv", false),
        (
            "The Thing",
            1982,
            "The.Thing.1982.1080p.Movie.Plus.Extras.mkv",
            true,
        ),
        (
            "City Lights",
            1931,
            "City.Lights.1931.Bonus.Material.Only.mkv",
            false,
        ),
        ("千年女优", 2001, "千年女优.2001.花絮.1080p.mkv", false),
        ("千年女优", 2001, "千年女优.2001.1080p.mkv", true),
    ] {
        let result = relevant(
            &json!([row(release, 1, "Torrentela")]),
            &pick(q, y, "movie"),
        );
        if result[0].is_null() == valid {
            failures.push(release);
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn conflicting_duplicate_evidence_must_be_reclassified_after_merge() {
    let opts = pick("Up", 2009, "movie");
    let exact = row("Up.2009.1080p.mkv", 1, "Knaben");
    let alternate = row("Disney.Pixar.Up.2009.2160p.mkv", 1, "SeedHub");
    for pair in [[exact.clone(), alternate.clone()], [alternate, exact]] {
        let first = relevant(&json!([pair[0]]), &opts);
        let second = relevant(&json!([pair[1]]), &opts);
        assert!(
            !first[0].is_null() && !second[0].is_null(),
            "{first} {second}"
        );
        assert_ne!(first[0]["less_certain"], second[0]["less_certain"]);
        let merged = call(
            "release-identity.mergeRows",
            &[json!([first[0], second[0]])],
        );
        let rechecked = relevant(&merged, &opts);
        let together = relevant(&json!(pair), &opts);
        assert_eq!(rechecked.as_array().unwrap().len(), 1);
        assert_eq!(rechecked[0]["title"], together[0]["title"]);
        assert_eq!(rechecked[0]["less_certain"], together[0]["less_certain"]);
        assert_eq!(
            rechecked[0]["uncertainty_reason"],
            together[0]["uncertainty_reason"]
        );
    }
}

#[test]
fn independent_spelling_and_sequel_controls() {
    for (q, y, title, keep) in [
        ("The Matrix", 1999, "Matrix.1999.2160p.mkv", true),
        ("The Prestige", 2006, "Prestige.2007.720p.mkv", false),
        ("The Menu", 2022, "Secret.Menu.2022.1080p.mkv", false),
        ("It", 2017, "Get.It.2017.BluRay.mkv", false),
        ("Up", 2009, "Disney.Pixar.Up.2009.BluRay.mkv", true),
        ("Rocky II", 1979, "Rocky.2.1979.BluRay.mkv", true),
        ("Rocky II", 1979, "Rocky.III.1979.BluRay.mkv", false),
        (
            "12 Angry Men",
            1957,
            "Twelve.Angry.Men.1957.1080p.mkv",
            true,
        ),
        ("WALL·E", 2008, "WALLE.2008.1080p.mkv", true),
        ("花样年华", 2000, "花樣年華.2000.1080p.mkv", true),
        ("It Chapter Two", 2019, "It.Chapter.2.2019.1080p.mkv", true),
        (
            "It Chapter Two",
            2019,
            "It.Chapter.One.2019.1080p.mkv",
            false,
        ),
        ("Dune: Part Two", 2024, "Dune.Part.II.2024.2160p.mkv", true),
        ("千与千寻", 2001, "千與千尋.2001.1080p.mkv", true),
        ("无间道", 2002, "無間道.2002.1080p.mkv", true),
        ("无间道", 2002, "無間道.2020.1080p.mkv", false),
    ] {
        let options = pick(q, y, "movie");
        let item = json!([row(title, 1, "Knaben")]);
        let res = relevant(&item, &options);
        assert_eq!(
            !res[0].is_null(),
            keep,
            "{title}: {}",
            call("stack-filter.explainSmartFilter", &[item, options])
        );
    }
}

#[test]
fn inferred_single_word_names_stay_visible_without_outranking_confirmed_aliases() {
    let mut opts = pick("The River", 2022, "movie");
    let input = json!([row("River.2022.1080p.mkv", 41, "Knaben")]);
    let exact = json!([row("The.River.2022.1080p.mkv", 42, "Knaben")]);
    assert_eq!(
        relevant(&input, &opts)[0]["uncertainty_reason"],
        "shortened_title"
    );
    assert_eq!(relevant(&exact, &opts)[0]["title"], exact[0]["title"]);
    assert!(relevant(&exact, &opts)[0]["less_certain"].is_null());
    opts["exactPickMeta"]["aliases"] = json!(["River"]);
    assert!(relevant(&input, &opts)[0]["less_certain"].is_null());
    assert_eq!(relevant(&input, &opts)[0]["title"], input[0]["title"]);
    opts["exactPickMeta"]["aliases"] = json!([]);
    assert_eq!(
        relevant(&input, &opts)[0]["uncertainty_reason"],
        "shortened_title"
    );
}

#[test]
fn identity_canonicalizes_repeated_topics_without_merging_conflicts() {
    let v1 = "00443214c74254b635cf84653a56d7c675be77df";
    let v2 = format!("1220{}", "ab".repeat(32));
    let keys = |text: &str| {
        call(
            "release-identity.torrentKeys",
            &[json!({"magnet_link":text})],
        )
    };
    let magnet = format!("magnet:?dn=demo&%78t=urn%3Abtih%3AABCDEFGHIJKLMNOPQRSTUVWXYZ234567&xt=urn:btih:{v1}&xt=urn:btmh:{v2}");
    assert_eq!(
        keys(&magnet),
        json!([format!("btih:{v1}"), format!("btmh:{v2}")])
    );
    assert_eq!(
        keys(&format!("{magnet}#&xt=urn:btih:fragment")),
        keys(&magnet)
    );
    for bad in [
        format!("{magnet}&xt=urn:btih:{}", "a".repeat(40)),
        format!("{magnet}&xt=urn:btmh:1220{}", "01".repeat(32)),
        format!("magnet:?dn=demo?xt=urn:btih:{v1}"),
        format!("magnet:?dn=xt=urn:btih:{v1}"),
        format!("magnet:?xt=urn:btih:{v1}%20"),
    ] {
        assert_eq!(keys(&bad), json!([]));
    }
}

#[test]
fn incrementally_merged_chunks_keep_votes_aliases_and_bridge_keys() {
    use tbot_native_shared::resources::identity::ReleaseMerger;
    let mut bridge = row("The Matrix.1999.UHD", 2, "SeedHub");
    bridge["magnet_link"] = row("Matrix", 3, "SeedHub")["magnet_link"].clone();
    let rows = vec![
        row("Matrix", 1, "BT4G"),
        row("The.Matrix.1999", 2, "Knaben"),
        row("The Matrix.1999.BluRay", 3, "Torrentela"),
        bridge,
        row("The.Matrix.1999.1080p", 1, "SeedHub"),
        row("Matrix.1999", 2, "Torrent Claw"),
        row("Matrix", 4, "Mini4k"),
    ];
    let mut accumulated = ReleaseMerger::default();
    for (i, v) in rows.iter().enumerate() {
        accumulated.append(vec![v.clone()]).unwrap();
        let prefix = call("release-identity.mergeRows", &[json!(&rows[..=i])]);
        assert_eq!(accumulated.len(), prefix.as_array().unwrap().len());
    }
    let expected = call("release-identity.mergeRows", &[json!(rows)]);
    assert_eq!(Value::Array(accumulated.finish()), expected);
    for n in 1..=rows.len() {
        let mut merged = ReleaseMerger::default();
        for group in rows.chunks(n) {
            merged.append(group.to_vec()).unwrap();
        }
        assert_eq!(Value::Array(merged.finish()), expected, "chunk size {n}");
    }
}

#[test]
fn distinct_alternatives_keep_original_fields_without_inheriting_activity() {
    use tbot_native_shared::resources::identity::expanded_releases;
    let mut base = row("Example", 7, "Knaben");
    base["resource_meta"] = json!({"activity":{"version":1,"source":"Knaben","checkedAt":42,
        "method":"source","seeders":12,"leechers":0},"folder":"keep"})
    .to_string()
    .into();
    let mut separate = row("Other", 8, "BT4G");
    separate.as_object_mut().unwrap().shift_remove("title");
    base["_altMagnets"] = json!([row("Example.2025.4K", 7, "LimeTorrents"), {}, separate]);
    let rows = expanded_releases(base).collect::<Vec<_>>();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["source"], "Knaben,LimeTorrents");
    assert_eq!(rows[1]["id"], 8);
    assert_eq!(rows[1]["title"], "Example");
    assert_eq!(rows[1]["source"], "BT4G");
    assert_eq!(rows[1]["_altMagnets"], json!([]));
    let meta: Value = serde_json::from_str(rows[1]["resource_meta"].as_str().unwrap()).unwrap();
    assert_eq!(meta, json!({"folder":"keep"}));
}
