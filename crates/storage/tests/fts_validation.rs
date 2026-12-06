use mnemosyne_storage::{
    IsolatedTempDir,
    fts_eval::{
        CURATED_CORPUS, CorpusCategory, GROUND_TRUTH_QUERIES, RetrievalStrategy,
        execute_strategy_query, run_full_text_validation, setup_curated_eval_db,
    },
};

#[test]
fn six_category_corpus_comparison_matches_deterministic_expectations() {
    let temp = IsolatedTempDir::new("fts-eval").expect("temp dir");
    let report = run_full_text_validation(temp.path(), 4, 2).expect("run fts validation");

    assert_eq!(report.curated_doc_count, CURATED_CORPUS.len());
    assert_eq!(report.ground_truth_query_count, GROUND_TRUTH_QUERIES.len());
    assert_eq!(report.curated_doc_count, 36);
    assert_eq!(report.ground_truth_query_count, 33);

    let find_cat = |strategy: RetrievalStrategy, cat: CorpusCategory| {
        report
            .category_metrics
            .iter()
            .find(|m| m.strategy == strategy && m.category == Some(cat))
            .expect("category metrics present")
    };
    let find_overall = |strategy: RetrievalStrategy| {
        report
            .overall_metrics
            .iter()
            .find(|m| m.strategy == strategy)
            .expect("overall metrics present")
    };

    // 1. FTS5 unicode61 default tokenizer:
    // - Misses continuous unspaced Chinese (Category 1) and 2-char embedded Chinese (Category 2).
    // - Succeeds on English prose (Category 3).
    // - Produces false positive on 'expected_revision' (matches C4-06 'expected revision') and misses PascalCase suffix 'SessionManager'.
    let u61_cat1 = find_cat(
        RetrievalStrategy::Fts5Unicode61,
        CorpusCategory::ContinuousChinese,
    );
    let u61_cat2 = find_cat(
        RetrievalStrategy::Fts5Unicode61,
        CorpusCategory::TwoCharChinese,
    );
    let u61_cat3 = find_cat(
        RetrievalStrategy::Fts5Unicode61,
        CorpusCategory::EnglishProse,
    );
    assert_eq!(u61_cat1.exact_match_queries, 0);
    assert_eq!(u61_cat1.micro_recall, 0.0);
    assert_eq!(u61_cat2.exact_match_queries, 0);
    assert_eq!(u61_cat2.micro_recall, 0.0);
    assert_eq!(u61_cat3.exact_match_queries, 5);

    // 2. FTS5 trigram tokenizer:
    // - 100% exact match across Categories 1, 3, 4, 5, and 6 (27 / 27 queries!).
    // - 0% recall on Category 2 (two-character Chinese keywords < 3 Unicode scalar values).
    for cat in [
        CorpusCategory::ContinuousChinese,
        CorpusCategory::EnglishProse,
        CorpusCategory::CodeIdentifiers,
        CorpusCategory::PathFragments,
        CorpusCategory::MixedCjkCode,
    ] {
        let m = find_cat(RetrievalStrategy::Fts5Trigram, cat);
        assert_eq!(
            m.exact_match_queries, m.query_count,
            "trigram should achieve 100% exact match on {:?}",
            cat
        );
        assert_eq!(m.micro_recall, 1.0);
        assert_eq!(m.micro_precision, 1.0);
    }
    let tri_cat2 = find_cat(
        RetrievalStrategy::Fts5Trigram,
        CorpusCategory::TwoCharChinese,
    );
    assert_eq!(tri_cat2.exact_match_queries, 0);
    assert_eq!(tri_cat2.micro_recall, 0.0);

    // 3. Contiguous Exact Substring (escaped LIKE):
    // - Recalls all 2-char Chinese keywords (Category 2 = 6/6) and single-phrase queries,
    // - Misses multi-term non-adjacent queries (Q3-03..Q3-05, Q6-05 -> 29/33 exact matches).
    let exact_cat2 = find_cat(
        RetrievalStrategy::ExactSubstring,
        CorpusCategory::TwoCharChinese,
    );
    assert_eq!(exact_cat2.exact_match_queries, 6);
    let exact_overall = find_overall(RetrievalStrategy::ExactSubstring);
    assert_eq!(exact_overall.exact_match_queries, 29);

    // 4. Hybrid Trigram (>= 3 chars) + Escaped Substring Fallback (< 3 chars):
    // - Achieves 100% exact match (33 / 33), 100% precision, and 100% recall across ALL 6 categories!
    let hybrid_overall = find_overall(RetrievalStrategy::HybridTrigramFallback);
    assert_eq!(hybrid_overall.exact_match_queries, 33);
    assert_eq!(hybrid_overall.micro_recall, 1.0);
    assert_eq!(hybrid_overall.micro_precision, 1.0);

    // Verify short-keyword <3 codepoint boundary probe
    for probe in &report.short_keyword_probes {
        if probe.char_len < 3 {
            assert_eq!(
                probe.trigram_hits, 0,
                "FTS5 trigram must return 0 hits for <3 char query '{}'",
                probe.query
            );
        } else {
            assert!(
                probe.trigram_hits > 0,
                "FTS5 trigram must match >=3 char query '{}'",
                probe.query
            );
        }
    }

    // Verify scaled index size invariants: trigram shadow index > unicode61 shadow index > 0
    let u61_fp = report
        .scaled_footprints
        .iter()
        .find(|f| f.label == "fts5_unicode61")
        .expect("u61 footprint");
    let tri_fp = report
        .scaled_footprints
        .iter()
        .find(|f| f.label == "fts5_trigram")
        .expect("trigram footprint");
    assert!(u61_fp.fts_shadow_bytes > 0);
    assert!(
        tri_fp.fts_shadow_bytes > u61_fp.fts_shadow_bytes,
        "trigram shadow tables ({}) should be larger than unicode61 ({})",
        tri_fp.fts_shadow_bytes,
        u61_fp.fts_shadow_bytes
    );
}

#[test]
fn special_characters_and_wildcards_are_safely_escaped() {
    let temp = IsolatedTempDir::new("fts-escape").expect("temp dir");
    let conn = setup_curated_eval_db(&temp.path().join("escape.db")).expect("setup db");

    // 1. Underscore '_' in escaped LIKE must NOT act as single-char wildcard matching 'expected revision' (C4-06)
    for strategy in [
        RetrievalStrategy::Fts5Trigram,
        RetrievalStrategy::ExactSubstring,
        RetrievalStrategy::HybridTrigramFallback,
    ] {
        let mut hits =
            execute_strategy_query(&conn, strategy, "expected_revision", 10).expect("query");
        hits.sort();
        assert_eq!(
            hits,
            vec!["C4-01".to_owned(), "C6-01".to_owned()],
            "underscore wildcard leak in {strategy:?}"
        );
    }

    // 2. Hostile FTS5 / LIKE syntax characters must never error or match everything
    let hostile_queries = [
        "%",
        "___",
        "!",
        "\"unclosed quote",
        "OR NOT AND NEAR/2",
        "title:secret*",
        r#"C:\path\with\"quotes"\and::colons-and-dashes"#,
        "   ",
        "",
    ];
    for strategy in RetrievalStrategy::ALL {
        for q in hostile_queries {
            let res = execute_strategy_query(&conn, strategy, q, 20)
                .expect("hostile query must not fail with SQL/FTS5 syntax error");
            if q == "%" || q == "___" {
                assert!(
                    res.is_empty(),
                    "wildcard literal '{q}' must not match arbitrary documents under {strategy:?}"
                );
            }
        }
    }
}
