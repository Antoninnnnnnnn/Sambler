use super::*;

const NNBSP: &str = "\u{202f}";
const NBSP: &str = "\u{a0}";

fn natural(language: Language) -> TextRules {
    TextRules {
        language,
        ..TextRules::default()
    }
}

fn options(light_punctuation: bool, typographic_spaces: bool, sentence_case: bool) -> TextOptions {
    TextOptions {
        light_punctuation,
        typographic_spaces,
        sentence_case,
        voice_commands: false,
    }
}

fn entry(heard: &str, written: &str) -> LexiconEntry {
    LexiconEntry {
        id: heard.into(),
        heard: heard.into(),
        written: written.into(),
        enabled: true,
        apply_in_faithful: false,
    }
}

fn expression(trigger: &str, text: &str) -> Expression {
    Expression {
        id: trigger.into(),
        trigger: trigger.into(),
        text: text.into(),
        enabled: true,
    }
}

#[test]
fn defaults_and_rule_snapshot_match_settings() {
    assert_eq!(
        TextRules::from_settings(&Settings::default()),
        TextRules::default()
    );
    let mut settings = Settings {
        language: Language::English,
        profile: RenderProfile::Faithful,
        text: options(false, true, false),
        ..Settings::default()
    };
    let rules = TextRules::from_settings(&settings);
    settings.text.typographic_spaces = false;
    assert_eq!(rules.language, Language::English);
    assert_eq!(rules.profile, RenderProfile::Faithful);
    assert_eq!(rules.options, options(false, true, false));
    assert!(rules.lexicon.is_empty() && rules.expressions.is_empty());
    assert!(!settings.text.typographic_spaces);
}

#[test]
fn faithful_preserves_admitted_bytes_with_all_switches_on() {
    let rules = TextRules {
        profile: RenderProfile::Faithful,
        expressions: vec![expression("signature", "Replacement")],
        lexicon: vec![entry("mardi", "jeudi")],
        ..TextRules::default()
    };
    let sample = "\t  signature ! mardi,,  mardi  \r\n\n3. 14 👩🏽‍💻  ";
    assert_eq!(render(sample, &rules), sample);
    assert_eq!(render("", &rules), "");
}

#[test]
fn faithful_lexicon_has_a_separate_opt_in() {
    let mut yes = entry("projet Mélusine", "pRoJet\nMÉLUSINE !");
    yes.apply_in_faithful = true;
    let mut disabled = entry("oui", "non");
    disabled.enabled = false;
    disabled.apply_in_faithful = true;
    let rules = TextRules {
        profile: RenderProfile::Faithful,
        lexicon: vec![yes, disabled, entry("bonjour", "au revoir")],
        ..TextRules::default()
    };
    assert_eq!(
        render("bonjour  PROJET MÉLUSINE ! oui", &rules),
        "bonjour  pRoJet\nMÉLUSINE ! ! oui"
    );
}

#[test]
fn french_typography_only() {
    let rules = TextRules {
        options: options(false, true, false),
        ..TextRules::default()
    };
    assert_eq!(
        render("salut  ; oui  : « vite  ! vraiment ? » , alors .", &rules),
        format!("salut{NNBSP}; oui{NBSP}: «{NNBSP}vite{NNBSP}! vraiment{NNBSP}?{NNBSP}», alors.")
    );
    assert_eq!(
        render("oui :non,,d'accord", &rules),
        format!("oui{NBSP}:non,,d'accord")
    );
}

#[test]
fn english_typography_only() {
    let rules = TextRules {
        options: options(false, true, false),
        ..natural(Language::English)
    };
    assert_eq!(
        render("yes  ,  now . good ; here : really ! what ?", &rules),
        "yes, now. good; here: really! what?"
    );
    assert_eq!(render("yes ,now", &rules), "yes,now");
}

#[test]
fn light_punctuation_only_repairs_clear_prose_artifacts() {
    let rules = TextRules {
        options: options(true, false, false),
        ..TextRules::default()
    };
    // Note: tight `key:value` without spaces (e.g. `nginx:latest`) is protected
    // as a technical token; a colon preceded by a space still gets spaced after.
    assert_eq!(
        render(
            "bonjour,,monsieur . encore!vraiment?oui;merci :demain",
            &rules
        ),
        "bonjour, monsieur. encore! vraiment? oui; merci : demain"
    );
    assert_eq!(
        render("oui  ; non?? sérieux... parfait?!", &rules),
        "oui  ; non?? sérieux... parfait?!"
    );
}

#[test]
fn sentence_case_only_preserves_the_existing_case_and_spacing() {
    let rules = TextRules {
        options: options(false, false, true),
        ..TextRules::default()
    };
    assert_eq!(
        render("  «été  . oui!ça?déjà. iPhone et SNCF», encore", &rules),
        "  «Été  . Oui!Ça?Déjà. iPhone et SNCF», encore"
    );
    assert_eq!(render("e\u{301}té", &rules), "E\u{301}té");
}

#[test]
fn all_prose_options_off() {
    let rules = TextRules {
        options: options(false, false, false),
        ..TextRules::default()
    };
    let sample = "l'été  ! oui,,merci .\n\nà 9 h 05";
    assert_eq!(render(sample, &rules), sample);
}

#[test]
fn french_documentation_examples_preserve_meaning() {
    for (input, expected) in [
        ("rendez-vous jeudi à 14 h", "Rendez-vous jeudi à 14 h"),
        (
            "je ne peux pas mardi, mais jeudi oui",
            "Je ne peux pas mardi, mais jeudi oui",
        ),
        (
            "je peux mardi, pardon jeudi à 14 h",
            "Je peux mardi, pardon jeudi à 14 h",
        ),
        ("l'été à 9 h 05", "L'été à 9 h 05"),
        ("l’été à 9 h 05", "L’été à 9 h 05"),
        (
            "c'est très très important pour Mme Dupont",
            "C'est très très important pour Mme Dupont",
        ),
    ] {
        assert_eq!(render(input, &TextRules::default()), expected);
    }
}

#[test]
fn english_samples_keep_negation_repetition_and_no_added_period() {
    let rules = natural(Language::English);
    assert_eq!(
        render("i don't want Tuesday, but Thursday yes", &rules),
        "I don't want Tuesday, but Thursday yes"
    );
    assert_eq!(
        render("it was very very quiet", &rules),
        "It was very very quiet"
    );
    assert_eq!(
        render(
            "There's one and there's another: the Dudley and the Flint.",
            &rules
        ),
        "There's one and there's another: the Dudley and the Flint."
    );
}

#[test]
fn dates_times_and_amounts_survive_even_if_spacing_is_unusual() {
    let rules = TextRules::default();
    for sample in [
        "3,14",
        "3.14",
        "14 h",
        "14:30",
        "1  000",
        "1\u{202f}000",
        "1\u{a0}000",
        "12,50  €",
        "€  1  000,50",
        "-12,50 €",
        "05/11/2026",
        "2026-11-20",
        "9  h  05",
        "14 : 30",
        "20  %",
        "3,  14",
        "3,,14",
        "1.2.3",
    ] {
        let input = format!("total : {sample} !");
        let expected = format!("Total{NBSP}: {sample}{NNBSP}!");
        assert_eq!(render(&input, &rules), expected, "{sample}");
    }
    for sample in ["$  1,005.50", "3 p.m.", "3:45 pm", "12:00 AM", "USD  15.00"] {
        let input = format!("at {sample} today");
        let expected = format!("At {sample} today");
        assert_eq!(
            render(&input, &natural(Language::English)),
            expected,
            "{sample}"
        );
    }
}

#[test]
fn ambiguous_numeric_seams_from_the_sdk_are_not_reinterpreted() {
    let joined = rambler_audio::join_segment_texts(["3.", "14"]);
    assert_eq!(joined, "3. 14");
    for language in [Language::French, Language::English] {
        let rules = natural(language);
        assert_eq!(render(&joined, &rules), joined);
        assert_eq!(
            render("c'est 3. 14 en tout. merci", &rules),
            "C'est 3. 14 en tout. Merci"
        );
        assert_eq!(
            render("3... 14 ou 3 . . . 14", &rules),
            "3... 14 ou 3 . . . 14"
        );
    }
}

#[test]
fn sentence_case_respects_abbreviations_ellipses_and_technical_case() {
    let rules = natural(Language::English);
    assert_eq!(
        render(
            "dr. watson met J. smith in the U.S. capital. then wrote it down",
            &rules
        ),
        "Dr. watson met J. smith in the U.S. capital. Then wrote it down"
    );
    assert_eq!(
        render("wait... please wait… yes. now!go", &rules),
        "Wait... please wait… yes. Now! Go"
    );
    assert_eq!(
        render("iPhone is ready. iOS works. déjà prêt", &rules),
        "iPhone is ready. iOS works. Déjà prêt"
    );
}

#[test]
fn technical_spans_are_opaque_in_both_languages() {
    let samples = [
        "https://example.test/a?x=1,2&y=oui",
        "http://example.test/abc#one:two",
        "www.example.test",
        "example.test:8080?key=value",
        "localhost:3000",
        "mailto:name+label@example.fr",
        "name+label@example.fr",
        "main.rs",
        "m.rs",
        "myFileName.txt",
        "2.schema.json",
        ".gitignore",
        "src/main.rs",
        r#""c:\Program  Files\main.rs""#,
        "C:\\x",
        "c:\\users\\foo.txt",
        "C:\\",
        "\\\\server\\share\\main.rs",
        "./main.rs",
        "../deps/main.rs",
        "/usr/bin/env",
        "foo::bar",
        "--dry-run",
        "snake_case",
        "foo_bar()",
        "foo++",
        "x==y",
        "a+b",
        "`if  no? yes,,x`",
        "```\nfoo  ? bar,,baz\n```",
        "👩🏽‍💻",
        "🇫🇷",
        "1️⃣",
        "!\u{fe0f}",
    ];
    for language in [Language::French, Language::English] {
        let rules = natural(language);
        for sample in samples {
            assert_eq!(render(sample, &rules), sample, "{sample}");
        }
    }
    assert_eq!(
        render("voir src/main.rs , merci !", &TextRules::default()),
        format!("Voir src/main.rs, merci{NNBSP}!")
    );
    assert_eq!(
        render("👩🏽‍💻 bonjour?oui", &TextRules::default()),
        format!("👩🏽‍💻 Bonjour{NNBSP}? Oui")
    );
}

#[test]
fn blank_lines_and_indent_are_preserved() {
    let rules = TextRules::default();
    assert_eq!(
        render("bonjour.\r\n\r\n  merci\rà bientôt\n", &rules),
        "Bonjour.\n\n  Merci\nà bientôt\n"
    );
    assert_eq!(render("\n\n", &rules), "\n\n");
}

#[test]
fn lexicon_uses_longest_match_after_the_join() {
    let rules = TextRules {
        lexicon: vec![
            entry("projet", "plan"),
            entry("projet mélusine", "projet Mélusine"),
        ],
        ..TextRules::default()
    };
    let sample = rambler_audio::join_segment_texts(["je lance le projet", "MÉLUSINE et un projet"]);
    assert_eq!(
        render(&sample, &rules),
        "Je lance le projet Mélusine et un plan"
    );
    assert_eq!(render("projet\u{a0}   mélusine", &rules), "projet Mélusine");
}

#[test]
fn lexicon_is_caseless_accent_sensitive_and_respects_word_boundaries() {
    let rules = TextRules {
        options: options(false, false, false),
        lexicon: vec![
            entry("été", "SUMMER"),
            entry("note", "MEMO"),
            entry("straße", "STREET"),
            entry("Σ", "sigma"),
        ],
        ..TextRules::default()
    };
    assert_eq!(
        render(
            "été ÉTÉ e\u{301}te\u{301} ete étéiste superété l’été notebook note noté STRASSE ς",
            &rules
        ),
        "SUMMER SUMMER SUMMER ete étéiste superété l’été notebook MEMO noté STREET sigma"
    );
}

#[test]
fn lexicon_equates_apostrophe_styles_without_matching_a_word_fragment() {
    let rules = TextRules {
        options: options(false, false, false),
        lexicon: vec![entry("l'été", "la saison"), entry("john’s", "his")],
        ..TextRules::default()
    };
    assert_eq!(
        render("L’ÉTÉ l'été lʼété l'ete l'étéiste John's Johnson's", &rules),
        "la saison la saison la saison l'ete l'étéiste his Johnson's"
    );
}

#[test]
fn lexicon_keeps_punctuation_significant() {
    let rules = TextRules {
        lexicon: vec![entry("hello, world", "one")],
        ..natural(Language::English)
    };
    assert_eq!(
        render("hello world; hello, world", &rules),
        "Hello world; one"
    );
}

#[test]
fn each_lexicon_occurrence_is_replaced_once_and_written_is_literal() {
    let mut disabled = entry("d", "never");
    disabled.enabled = false;
    let rules = TextRules {
        lexicon: vec![
            entry("a", "b"),
            entry("b", "c"),
            entry("x", "lower  !  Hi,,"),
            disabled,
        ],
        ..TextRules::default()
    };
    assert_eq!(render("a b a x d", &rules), "b c b lower  !  Hi,, d");
    assert_eq!(render("x", &rules), "lower  !  Hi,,");
}

#[test]
fn standalone_expression_expands_to_the_literal_multiline_signature() {
    let rules = TextRules {
        expressions: vec![expression(
            "insère ma formule courte",
            "bien à vous !\r\nÉlodie  MARTIN\n\nQA,,",
        )],
        lexicon: vec![entry("Élodie", "changed")],
        ..TextRules::default()
    };
    assert_eq!(
        render("« INSÈRE, MA formule-courte ! »", &rules),
        "bien à vous !\nÉlodie  MARTIN\n\nQA,,"
    );
    assert_eq!(
        render("insere ma formule courte", &rules),
        "Insere ma formule courte"
    );
}

#[test]
fn expression_matches_inside_a_sentence_and_keeps_surrounding_punctuation() {
    let rules = TextRules {
        expressions: vec![expression("add greeting", "hello  there\nfrom Jo !")],
        ..natural(Language::English)
    };
    assert_eq!(
        render("note: add—greeting. now go!", &rules),
        "Note: hello  there\nfrom Jo !. Now go!"
    );
    assert_eq!(render("preadd greetinging", &rules), "Preadd greetinging");
}

#[test]
fn expression_uses_word_boundaries_and_apostrophe_variants() {
    let rules = TextRules {
        expressions: vec![expression("l’été revient", "OK")],
        options: options(false, false, false),
        ..TextRules::default()
    };
    assert_eq!(render("l'ÉTÉ… revient", &rules), "OK");
    assert_eq!(render("l’ete revient", &rules), "l’ete revient");
    assert_eq!(render("l’été revenait", &rules), "l’été revenait");
    assert_eq!(render("l’été ☀️ revient", &rules), "l’été ☀️ revient");
}

#[test]
fn expressions_win_over_lexicon_and_neither_stage_rescans_payloads() {
    let mut off = expression("off", "should not render");
    off.enabled = false;
    let rules = TextRules {
        expressions: vec![
            expression("short", "loser"),
            expression("short signature", "second"),
            expression("second", "third"),
            off,
        ],
        lexicon: vec![
            entry("short signature", "lexicon loss"),
            entry("second", "casing loss"),
            entry("alpha", "short signature"),
        ],
        ..natural(Language::English)
    };
    assert_eq!(
        render("short signature, second, alpha, off", &rules),
        "second, third, short signature, off"
    );
}

#[test]
fn expressions_and_lexicon_never_consume_explicit_line_breaks() {
    let rules = TextRules {
        expressions: vec![expression("add signature", "Jo\nQA")],
        lexicon: vec![entry("projet Mélusine", "match")],
        ..TextRules::default()
    };
    assert_eq!(
        render("add\nsignature\nprojet\nMélusine", &rules),
        "Add\nsignature\nprojet\nMélusine"
    );
    assert_eq!(render("\nadd signature\n", &rules), "\nJo\nQA\n");
}

#[test]
fn validation_reports_duplicates_cross_kind_collisions_and_containment() {
    use RuleConflictReason as Reason;
    let lexicon = [
        entry("projet MÉLUSINE", "a"),
        entry("Projet  me\u{301}lusine", "b"),
        entry("formule-courte", "c"),
    ];
    let expressions = [
        expression("formule courte", "a"),
        expression("FORMULE, COURTE !", "b"),
        expression("insère formule courte maintenant", "c"),
        expression("contreformule courte", "d"),
    ];
    let conflicts = validate_rules(&lexicon, &expressions);
    let pairs = |reason| conflicts.iter().filter(|c| c.reason == reason).count();
    assert_eq!(pairs(Reason::DuplicateHeard), 1);
    assert_eq!(pairs(Reason::DuplicateTrigger), 1);
    assert_eq!(pairs(Reason::TriggerShadowsHeard), 2);
    assert_eq!(pairs(Reason::TriggerOverlap), 2);
    assert!(conflicts.iter().any(|c| {
        c.reason == Reason::TriggerOverlap
            && c.rule.id == "formule courte"
            && c.related
                .as_ref()
                .is_some_and(|r| r.id == "insère formule courte maintenant")
    }));
}

#[test]
fn validation_reports_empty_unmatchable_and_multiline_fields_for_enabled_rules() {
    use RuleConflictReason as Reason;
    let entries = [entry("  ", " \t"), entry("…", "x"), entry("a\nb", "y")];
    let mut disabled = expression("", "");
    disabled.enabled = false;
    let expressions = [expression("«?!»", ""), disabled];
    let conflicts = validate_rules(&entries, &expressions);
    assert_eq!(conflicts.len(), 6);
    for reason in [
        Reason::EmptyMatch,
        Reason::EmptyReplacement,
        Reason::NoMatchableWords,
        Reason::MultilineMatch,
    ] {
        assert!(
            conflicts
                .iter()
                .any(|c| c.reason == reason && c.related.is_none())
        );
    }
    assert!(conflicts.iter().all(|c| !c.rule.id.is_empty()));
    let rules = TextRules {
        lexicon: entries.to_vec(),
        expressions: expressions.to_vec(),
        ..TextRules::default()
    };
    assert_eq!(render("a\nb …", &rules), "A\nb …");
}

#[test]
fn first_configured_rule_wins_ties_even_without_validation() {
    let rules = TextRules {
        lexicon: vec![entry("yes", "one"), entry("YES", "two")],
        expressions: vec![expression("hello", "first"), expression("HELLO!", "second")],
        ..TextRules::default()
    };
    assert_eq!(render("HELLO YES", &rules), "first one");
}

#[test]
fn preview_and_render_agree() {
    let rules = TextRules {
        expressions: vec![expression("signature", "Jo\nQA")],
        ..TextRules::default()
    };
    assert_eq!(
        preview("bonjour ! signature", &rules),
        render("bonjour ! signature", &rules)
    );
}

#[test]
fn spoken_breaks_use_the_joined_take_and_sentence_case() {
    let rules = TextRules::default();
    let sample = rambler_audio::join_segment_texts([
        "bonjour. À LA",
        "LIGNE, merci, nouveau paragraphe. à bientôt, nouvelle ligne, fin",
    ]);
    // Preceding `.` before a spoken break command is preserved.
    assert_eq!(render(&sample, &rules), "Bonjour.\nMerci\n\nÀ bientôt\nFin");
    assert_eq!(preview(&sample, &rules), render(&sample, &rules));
    assert_eq!(render("Nouvelle ligne.", &rules), "\n");
    assert_eq!(render("à la ligne nouveau paragraphe", &rules), "\n\n\n");
    assert_eq!(
        render("bonjour à la ligne, voici", &rules),
        "Bonjour\nVoici"
    );
    assert_eq!(
        render("bonjour, à\tla ligne, voici", &rules),
        "Bonjour\nVoici"
    );
    assert_eq!(
        render("oui ! À la ligne, c'est fini.", &rules),
        format!("Oui{NNBSP}!\nC'est fini.")
    );
}

#[test]
fn spoken_quotes_and_parentheses_follow_french_typography() {
    let rules = TextRules::default();
    let sample = "elle dit, ouvrez les GUILLEMETS, oui, fermez les guillemets, puis ouvrez la parenthèse, bas, fermez la parenthèse.";
    assert_eq!(
        render(sample, &rules),
        format!("Elle dit «{NNBSP}oui{NNBSP}», puis (bas).")
    );
    let mut raw = rules;
    raw.options = options(false, false, false);
    raw.options.voice_commands = true;
    assert_eq!(render(sample, &raw), "elle dit «oui», puis (bas).");
    assert_eq!(render("oui, à la ligne, non", &raw), "oui\nnon");
    assert_eq!(
        render(
            "ouvrez la parenthèse ouvrez la parenthèse oui fermez la parenthèse fermez la parenthèse",
            &raw
        ),
        "((oui))"
    );
}

#[test]
fn spoken_layout_needs_natural_enabled_and_french() {
    let input = "Bonjour, à la ligne, merci.";
    let mut rules = TextRules::default();
    rules.options.voice_commands = false;
    assert_eq!(render(input, &rules), input);
    rules.options.voice_commands = true;
    rules.profile = RenderProfile::Faithful;
    assert_eq!(render(input, &rules), input);
    rules.profile = RenderProfile::Natural;
    rules.language = Language::English;
    assert_eq!(render(input, &rules), input);
}

#[test]
fn spoken_layout_preserves_literal_and_ambiguous_content() {
    let mut rules = TextRules {
        options: TextOptions {
            voice_commands: true,
            ..options(false, false, false)
        },
        ..TextRules::default()
    };
    for input in [
        "il est allé à la ligne 3 du tableau",
        "il est allé, à la ligne 3 du tableau",
        "le texte continue à la ligne.",
        "ce nouveau paragraphe est court",
        "j'ai créé une nouvelle ligne ce matin",
        "à la ligne 7 du tableau",
        "n'ouvrez les guillemets que si nécessaire",
        "préouvrez les guillemets",
        "ouvrez les guillemetsanglais",
        "à la ligne_suffixe",
        "`ouvrez les guillemets`",
        "```\nÀ la ligne, voici\n```",
        r#""C:\\mon dossier\\ouvrez la parenthèse""#,
        "https://example.test/ouvrez les guillemets",
        "example.test/fermez la parenthèse",
        "https://example.test/?x=à la ligne, merci",
        "voir Mme Dupont et M. à la ligne suivante",
    ] {
        assert_eq!(render(input, &rules), input, "{input}");
    }
    rules.expressions = vec![
        expression("insère ma formule", "à la ligne, ouvrez les guillemets"),
        expression("nouvelle ligne", "expression prioritaire"),
    ];
    rules.lexicon = vec![
        entry("allé", "parti"),
        entry("citation", "ouvrez la parenthèse"),
    ];
    assert_eq!(
        render("insère ma formule, nouvelle ligne, citation", &rules),
        "à la ligne, ouvrez les guillemets, expression prioritaire, ouvrez la parenthèse"
    );
    assert_eq!(
        render("Il est allé à la ligne suivante", &rules),
        "Il est parti à la ligne suivante"
    );
}

#[test]
fn voice_command_help_matches_the_renderer() {
    use crate::i18n::Locale;

    let fr_rules = TextRules::default();
    for locale in [Locale::Fr, Locale::En] {
        let entries = voice_commands(Language::French, locale);
        assert_eq!(entries.len(), 7);
        for entry in entries {
            let expected = entry.result.replace('↵', "\n");
            assert_eq!(
                render(&entry.spoken, &fr_rules),
                expected,
                "{}",
                entry.spoken
            );
            assert!(!entry.description.is_empty());
        }
    }

    let en_rules = TextRules {
        language: Language::English,
        ..TextRules::default()
    };
    for locale in [Locale::Fr, Locale::En] {
        let entries = voice_commands(Language::English, locale);
        assert_eq!(entries.len(), 7);
        for entry in entries {
            let expected = entry.result.replace('↵', "\n");
            assert_eq!(
                render(&entry.spoken, &en_rules),
                expected,
                "{}",
                entry.spoken
            );
            assert!(!entry.description.is_empty());
        }
    }

    // Auto follows UI locale for the help catalog.
    assert_eq!(
        voice_commands(Language::Auto, Locale::Fr)[0].spoken,
        "à la ligne"
    );
    assert_eq!(
        voice_commands(Language::Auto, Locale::En)[0].spoken,
        "new line"
    );
}

#[test]
fn english_spoken_layout_commands_format_breaks_quotes_and_parens() {
    let rules = TextRules {
        language: Language::English,
        ..TextRules::default()
    };

    // Breaks and sentence case after new line / next line / line break / paragraphs.
    assert_eq!(
        render(
            "hello. New line, thank you. New paragraph. see you soon.",
            &rules
        ),
        "Hello.\nThank you.\n\nSee you soon."
    );
    assert_eq!(render("hello new line, world", &rules), "Hello\nWorld");
    assert_eq!(
        render("first line. Next line. second line", &rules),
        "First line.\nSecond line"
    );
    assert_eq!(
        render("first part. Line break. second part", &rules),
        "First part.\nSecond part"
    );
    assert_eq!(
        render("first section. Next paragraph. second section", &rules),
        "First section.\n\nSecond section"
    );
    assert_eq!(render("new line new paragraph", &rules), "\n\n\n");

    // Period new line & full stop new line with period deduplication.
    assert_eq!(
        render("we are done period new line moving on.", &rules),
        "We are done.\nMoving on."
    );
    assert_eq!(
        render("we are done. Period new line. moving on.", &rules),
        "We are done.\nMoving on."
    );
    assert_eq!(
        render("we are done full stop new line moving on.", &rules),
        "We are done.\nMoving on."
    );
    assert_eq!(
        render("we are done! Full stop new line. moving on.", &rules),
        "We are done!\nMoving on."
    );

    // Quotes and parentheses spacing (including plural/short variants).
    assert_eq!(
        render(
            "she said, open quote, yes, close quote, then open parenthesis, note, close parenthesis.",
            &rules
        ),
        "She said \"yes\", then (note)."
    );
    assert_eq!(
        render(
            "he replied open quotes fine close quotes! Also open paren draft close paren.",
            &rules
        ),
        "He replied \"fine\"! Also (draft)."
    );
    assert_eq!(
        render(
            "open paren open quote nested close quote close paren",
            &rules
        ),
        "(\"Nested\")"
    );
    assert_eq!(
        render(
            "see open paren open quote nested close quote close paren now",
            &rules
        ),
        "See (\"nested\") now"
    );

    // Auto language detects English prose and applies English voice commands.
    let auto_rules = TextRules {
        language: Language::Auto,
        ..TextRules::default()
    };
    assert_eq!(
        render(
            "Thanks for the update. New line. Please review the draft.",
            &auto_rules
        ),
        "Thanks for the update.\nPlease review the draft."
    );

    // English commands do not run in French, German, Faithful, or when disabled.
    let sample = "Hello, new line, world.";
    let mut fr = rules.clone();
    fr.language = Language::French;
    assert_eq!(render(sample, &fr), sample);
    let mut de = rules.clone();
    de.language = Language::German;
    assert_eq!(render(sample, &de), sample);
    let mut faithful = rules.clone();
    faithful.profile = RenderProfile::Faithful;
    assert_eq!(render(sample, &faithful), sample);
    let mut disabled = rules.clone();
    disabled.options.voice_commands = false;
    assert_eq!(render(sample, &disabled), sample);
}

#[test]
fn english_spoken_layout_rejects_false_positives_and_protected_spans() {
    let rules = TextRules {
        language: Language::English,
        options: TextOptions {
            voice_commands: true,
            ..options(false, false, false)
        },
        ..TextRules::default()
    };
    for input in [
        "I added a new line, and it works",
        "I bought a new line of shoes",
        "Read the next line, please",
        "Write a new paragraph, then review",
        "Start a new paragraph, then continue",
        "Each next paragraph, we check",
        "Keep every new line, always",
        "See new line 3 in the table",
        "Period new line 3 is wrong",
        "Full stop new line 2",
        "Add a line break, then save",
        "Use a line break here",
        "non-new line, test",
        "new line-up, ready",
        "`open quote`",
        "`new line`",
        "```\nnew line, hello\n```",
        "https://example.test/open quote",
        "example.test/close parenthesis",
        "https://example.test/?q=new line, ok",
    ] {
        assert_eq!(render(input, &rules), input, "{input}");
    }
}

#[test]
fn clean_prose_is_idempotent_with_all_switch_combinations() {
    for language in [Language::French, Language::English] {
        for mask in 0..8 {
            let rules = TextRules {
                options: options(mask & 1 != 0, mask & 2 != 0, mask & 4 != 0),
                ..natural(language)
            };
            for input in [
                "l’été à 9 h 05. merci !",
                "salut  ;«déjà?» oui,,encore ?!",
                "lisez src/main.rs et écrivez à qa@example.org !",
                "hello. wait... yes . go!now",
                "after 3. 14 no, , yes. Café 🇫🇷",
                "42  € ?! c'est ça\n\nUne autre ligne.",
            ] {
                let clean = render(input, &rules);
                assert_eq!(
                    render(&clean, &rules),
                    clean,
                    "starting from {input:?}, {language:?}, mask {mask}"
                );
            }
        }
    }
}

#[test]
fn french_guillemets_replace_straight_quotes_from_rambler() {
    let rules = crate::text::TextRules::from_settings(&crate::settings::Settings::default());
    let real = "Bonjour Claire,\n\nMerci pour ton retour. \"Parfait\".";
    assert_eq!(
        crate::text::render(real, &rules),
        "Bonjour Claire,\n\nMerci pour ton retour. «\u{202f}Parfait\u{202f}»."
    );
    assert_eq!(
        crate::text::render(
            "Bonjour Claire, merci pour ton retour.\n\n\"Parfait\"",
            &rules
        ),
        "Bonjour Claire, merci pour ton retour.\n\n«\u{202f}Parfait\u{202f}»"
    );
    // Odd count, URL and code stay as received.
    assert_eq!(crate::text::render("Un \" seul", &rules), "Un \" seul");
    assert!(
        crate::text::render("Ouvre \"https://exemple.fr\"", &rules)
            .contains("\"https://exemple.fr\"")
    );
    assert!(crate::text::render("Mets name=\"valeur\"", &rules).contains("name=\"valeur\""));
}

#[test]
fn french_guillemets_respect_language_profile_and_app_overrides() {
    let base = crate::text::TextRules::from_settings(&crate::settings::Settings::default());
    let quoted = "He said \"fine\".";
    let mut english = base.clone();
    english.language = crate::model::Language::English;
    assert_eq!(crate::text::render(quoted, &english), quoted);
    let mut faithful = base.clone();
    faithful.profile = crate::model::RenderProfile::Faithful;
    assert_eq!(
        crate::text::render("Il a dit \"oui\".", &faithful),
        "Il a dit \"oui\"."
    );
    // A per-app style turning typographic spaces off (e.g. VS Code) keeps quotes.
    let mut no_typography = base.clone();
    no_typography.options.typographic_spaces = false;
    assert!(crate::text::render("Il a dit \"oui\".", &no_typography).contains("\"oui\""));
}

#[test]
fn auto_language_picks_the_typography_per_take() {
    let mut rules = crate::text::TextRules::from_settings(&crate::settings::Settings::default());
    assert_eq!(rules.language, crate::model::Language::French);
    rules.language = crate::model::Language::Auto;
    assert_eq!(
        crate::text::render("Il a dit \"parfait\" pour la réunion.", &rules),
        "Il a dit «\u{202f}parfait\u{202f}» pour la réunion."
    );
    assert_eq!(
        crate::text::render("He said \"great\" for the meeting.", &rules),
        "He said \"great\" for the meeting."
    );
    assert_eq!(
        crate::text::render("Can you join the call ?", &rules),
        "Can you join the call?"
    );
}

#[test]
fn spoken_breaks_preserve_preceding_period_and_reject_false_positives() {
    let rules = TextRules::default();
    assert_eq!(
        render(
            "Nous avons validé le budget. Nouveau paragraphe. Passons au planning.",
            &rules
        ),
        "Nous avons validé le budget.\n\nPassons au planning."
    );
    // False positives in ordinary prose must never be mutilated.
    assert_eq!(
        render("Bonjour. Nouvelle ligne de métro inaugurée demain.", &rules),
        "Bonjour. Nouvelle ligne de métro inaugurée demain."
    );
    assert_eq!(
        render("J'ai ajouté une nouvelle ligne, et voilà.", &rules),
        "J'ai ajouté une nouvelle ligne, et voilà."
    );
    // Multi-byte ellipsis before a spoken break must not panic or mis-slice UTF-8.
    assert_eq!(
        render("Attends… à la ligne, merci.", &rules),
        "Attends…\nMerci."
    );
}

#[test]
fn spoken_layout_supports_french_phrasing_variants() {
    let rules = TextRules::default();
    assert_eq!(
        render("Bonjour. Retour à la ligne. Suite.", &rules),
        "Bonjour.\nSuite."
    );
    assert_eq!(
        render("Bonjour. Saut de ligne. Suite.", &rules),
        "Bonjour.\nSuite."
    );
    assert_eq!(
        render(
            "Nous avons fini point à la ligne passons à la suite.",
            &rules
        ),
        "Nous avons fini.\nPassons à la suite."
    );
    // Do not duplicate the period when one already precedes "point à la ligne".
    assert_eq!(
        render(
            "Nous avons fini. Point à la ligne. Passons à la suite.",
            &rules
        ),
        "Nous avons fini.\nPassons à la suite."
    );
    assert_eq!(
        render(
            "Elle dit ouvre les guillemets oui ferme les guillemets puis ouvre la parenthèse note ferme la parenthèse.",
            &rules
        ),
        format!("Elle dit «{NNBSP}oui{NNBSP}» puis (note).")
    );
    // Variants still respect false-positive guards.
    assert_eq!(
        render("Un retour à la ligne, c'est mieux.", &rules),
        "Un retour à la ligne, c'est mieux."
    );
    assert_eq!(
        render("Un saut de ligne, puis un espace.", &rules),
        "Un saut de ligne, puis un espace."
    );
    assert_eq!(
        render("Point à la ligne 3 du tableau.", &rules),
        "Point à la ligne 3 du tableau."
    );
    assert_eq!(
        render("N'ouvre les guillemets que si besoin.", &rules),
        "N'ouvre les guillemets que si besoin."
    );
}

#[test]
fn urls_prose_slashes_iso_timestamps_and_technical_colons() {
    let rules = natural(Language::French);
    assert_eq!(
        render("Visite https://example.fr. ensuite...", &rules),
        "Visite https://example.fr. Ensuite..."
    );
    assert_eq!(
        render("Regarde https://example.fr!", &rules),
        format!("Regarde https://example.fr{NNBSP}!")
    );
    assert_eq!(
        render("Regarde https://example.fr!", &natural(Language::English)),
        "Regarde https://example.fr!"
    );
    assert_eq!(
        render(
            "Voir (https://example.fr) et https://fr.wikipedia.org/wiki/Rust_(langage). ensuite",
            &rules
        ),
        "Voir (https://example.fr) et https://fr.wikipedia.org/wiki/Rust_(langage). Ensuite"
    );
    // Ordinary prose slashes are not treated as file paths.
    assert_eq!(render("oui/non?", &rules), format!("Oui/non{NNBSP}?"));
    assert_eq!(render("et/ou demain", &rules), "Et/ou demain");
    // ISO-8601 timestamps and tight technical key:value tokens get no NBSP before ':'.
    assert_eq!(
        render(
            "Le log 2026-11-20T14:30:00Z sur nginx:latest avec hover:bg-red-500 !",
            &rules
        ),
        format!("Le log 2026-11-20T14:30:00Z sur nginx:latest avec hover:bg-red-500{NNBSP}!")
    );
}

#[test]
fn sentence_case_rearms_after_blank_paragraph_and_literal_expressions() {
    let rules = TextRules {
        expressions: vec![
            expression("salut", "Bonjour !"),
            expression("sig", "Cordialement.\n"),
            expression("merci", "Merci beaucoup."),
        ],
        ..natural(Language::French)
    };
    assert_eq!(
        render("Titre\n\nvoici la suite", &rules),
        "Titre\n\nVoici la suite"
    );
    assert_eq!(
        render("salut comment vas-tu ?", &rules),
        format!("Bonjour ! Comment vas-tu{NNBSP}?")
    );
    assert_eq!(render("sig à demain", &rules), "Cordialement.\n À demain");
    assert_eq!(render("merci à demain", &rules), "Merci beaucoup. À demain");
}

#[test]
fn auto_language_and_quotes_handle_real_french_dictations() {
    let rules = TextRules::from_settings(&Settings::default());
    assert_eq!(
        render("Paul a dit \"oui\" !", &rules),
        format!("Paul a dit «{NNBSP}oui{NNBSP}»{NNBSP}!")
    );
    assert_eq!(
        render("Pierre a fini !", &rules),
        format!("Pierre a fini{NNBSP}!")
    );
    assert_eq!(
        render("Voir https://example.com/in/the/docs/for/you ?", &rules),
        format!("Voir https://example.com/in/the/docs/for/you{NNBSP}?")
    );
    assert_eq!(
        render("Un écran de 27\" avec mention “parfait” !", &rules),
        format!("Un écran de 27\" avec mention «{NNBSP}parfait{NNBSP}»{NNBSP}!")
    );
    let cli = render("git commit -m \"fix\" et let x = \"val\";", &rules);
    assert!(cli.contains("-m \"fix\""));
    assert!(cli.contains("= \"val\""));
    assert!(!cli.contains('«') && !cli.contains('»'));
}

#[test]
fn validation_enforces_rule_count_and_field_length_bounds() {
    use RuleConflictReason as Reason;

    let too_many_lexicon: Vec<LexiconEntry> = (0..=MAX_LEXICON_ENTRIES)
        .map(|i| entry(&format!("mot{i}"), &format!("remplacement{i}")))
        .collect();
    let conflicts = validate_rules(&too_many_lexicon, &[]);
    assert!(conflicts.iter().any(|c| c.reason == Reason::TooManyRules));

    let too_many_expressions: Vec<Expression> = (0..=MAX_EXPRESSIONS)
        .map(|i| expression(&format!("declencheur{i}"), &format!("texte{i}")))
        .collect();
    let conflicts = validate_rules(&[], &too_many_expressions);
    assert!(conflicts.iter().any(|c| c.reason == Reason::TooManyRules));

    let long_match = entry(&"a".repeat(MAX_MATCH_CHARS + 1), "ok");
    let long_written = entry("ok", &"b".repeat(MAX_LEXICON_WRITTEN_CHARS + 1));
    let long_expr = expression("trig", &"c".repeat(MAX_EXPRESSION_TEXT_CHARS + 1));
    let conflicts = validate_rules(&[long_match, long_written], &[long_expr]);
    assert_eq!(
        conflicts
            .iter()
            .filter(|c| c.reason == Reason::FieldTooLong)
            .count(),
        3
    );
}

#[test]
fn multilingual_prose_preserves_cjk_spacing_and_handles_non_french_scripts() {
    // Japanese / Chinese must not insert ASCII spaces after punctuation.
    assert_eq!(
        render(
            "木曜日は無理です。火曜日:大丈夫ですか？",
            &natural(Language::Japanese)
        ),
        "木曜日は無理です。火曜日:大丈夫ですか？"
    );
    assert_eq!(
        render("你好,世界。", &natural(Language::ChineseSimplified)),
        "你好,世界。"
    );
    // Spanish / German / Arabic / Hindi do not receive French NBSP or guillemets.
    assert_eq!(
        render("¿hola? bien!", &natural(Language::Spanish)),
        "¿Hola? Bien!"
    );
    assert_eq!(
        render("hallo! \"gut\"?", &natural(Language::German)),
        "Hallo! \"Gut\"?"
    );
    assert_eq!(
        render("مرحبا؟ شكرا", &natural(Language::Arabic)),
        "مرحبا؟ شكرا"
    );
    assert_eq!(
        render("नमस्ते। धन्यवाद", &natural(Language::Hindi)),
        "नमस्ते। धन्यवाद"
    );
}

#[test]
fn multilingual_prose_turkish_greek_spanish_arabic_hindi_cjk_and_abbreviations() {
    // Turkish dotted/dotless i casing (including decomposed i + U+0307).
    assert_eq!(
        render("iyi günler. istanbul'da.", &natural(Language::Turkish)),
        "İyi günler. İstanbul'da."
    );
    assert_eq!(
        render("ılık hava. i\u{0307}yi.", &natural(Language::Turkish)),
        "Ilık hava. I\u{0307}yi."
    );

    // Greek question mark (`;` and U+037E) rearms sentence case only in Greek.
    assert_eq!(
        render("τι κάνεις; καλά.", &natural(Language::Greek)),
        "Τι κάνεις; Καλά."
    );
    assert_eq!(
        render("τι κάνεις\u{037e} καλά.", &natural(Language::Greek)),
        "Τι κάνεις\u{037e} Καλά."
    );
    assert_eq!(render("yes; no.", &natural(Language::English)), "Yes; no.");

    // Spanish inverted punctuation spacing and sentence-final `no.`.
    assert_eq!(
        render("hola.¿cómo estás?", &natural(Language::Spanish)),
        "Hola. ¿Cómo estás?"
    );
    assert_eq!(
        render("hola!¡qué bien!", &natural(Language::Spanish)),
        "Hola! ¡Qué bien!"
    );
    assert_eq!(
        render("dijo que no. mañana", &natural(Language::Spanish)),
        "Dijo que no. Mañana"
    );
    assert_eq!(
        render("he said no. tomorrow", &natural(Language::English)),
        "He said no. Tomorrow"
    );
    assert_eq!(
        render("item no. 5 is ready", &natural(Language::English)),
        "Item no. 5 is ready"
    );

    // Arabic, Urdu, and Hindi punctuation spacing and double Arabic comma collapse.
    assert_eq!(render("مرحبا ؟", &natural(Language::Arabic)), "مرحبا؟");
    assert_eq!(
        render("مرحبا،،شكرا", &natural(Language::Arabic)),
        "مرحبا، شكرا"
    );
    assert_eq!(render("مرحبا ؟!", &natural(Language::Arabic)), "مرحبا؟!");
    assert_eq!(
        render("नमस्ते।धन्यवाद", &natural(Language::Hindi)),
        "नमस्ते। धन्यवाद"
    );
    assert_eq!(
        render("नमस्ते॥धन्यवाद", &natural(Language::Hindi)),
        "नमस्ते॥ धन्यवाद"
    );
    assert_eq!(
        render("ہیلو ۔شکریہ", &natural(Language::Urdu)),
        "ہیلو۔ شکریہ"
    );

    // CJK / Indic URL boundaries do not swallow trailing non-Latin punctuation or prose.
    let cjk_url = "https://example.com。次の文";
    assert_eq!(render(cjk_url, &natural(Language::Japanese)), cjk_url);
    let spans: Vec<&str> = prose::special_units(cjk_url)
        .map(|(range, _)| &cjk_url[range])
        .collect();
    assert_eq!(spans, vec!["https://example.com"]);
    assert_eq!(
        render("https://example.com。next", &natural(Language::English)),
        "https://example.com。Next"
    );
    assert_eq!(
        render("https://example.com।धन्यवाद", &natural(Language::Hindi)),
        "https://example.com। धन्यवाद"
    );

    // German, Spanish, and Russian dotted abbreviations do not rearm sentence case.
    assert_eq!(
        render("ich komme, z.B. am Montag", &natural(Language::German)),
        "Ich komme, z.B. am Montag"
    );
    assert_eq!(
        render(
            "das heißt, d.h. morgen und u.a. heute",
            &natural(Language::German)
        ),
        "Das heißt, d.h. morgen und u.a. heute"
    );
    assert_eq!(
        render("por ejemplo, p.ej. mañana", &natural(Language::Spanish)),
        "Por ejemplo, p.ej. mañana"
    );
    assert_eq!(
        render("это, т.е. завтра и т.д. далее", &natural(Language::Russian)),
        "Это, т.е. завтра и т.д. далее"
    );
}

#[test]
fn closing_delimiters_keep_the_mark_of_the_surrounding_sentence() {
    let french = natural(Language::French);
    let english = natural(Language::English);
    assert_eq!(
        render(
            "Il a dit ouvrez les guillemets bonjour fermez les guillemets. Ensuite, il est parti.",
            &french
        ),
        format!("Il a dit «{NNBSP}bonjour{NNBSP}». Ensuite, il est parti.")
    );
    assert_eq!(
        render(
            "J'ai noté ouvrez la parenthèse important fermez la parenthèse.",
            &french
        ),
        "J'ai noté (important)."
    );
    assert_eq!(
        render(
            "She said open quote hello close quote. Then, she left.",
            &english
        ),
        "She said \"hello\". Then, she left."
    );
    assert_eq!(
        render("open quote. yes, close quote, he said", &english),
        "\"Yes\", he said"
    );
    // A pause before the next command is still removed.
    assert_eq!(
        render("open paren open quote a close quote, close paren", &english),
        "(\"A\")"
    );
}

#[test]
fn a_phrase_only_bounds_the_previous_command_when_it_is_one() {
    let mut rules = natural(Language::French);
    rules.options = options(false, false, false);
    rules.options.voice_commands = true;
    for input in [
        // The second phrase is a table reference, a URL or a compound word.
        "nouvelle ligne à la ligne 3",
        "nouvelle ligne point à la ligne 3",
        "nouvelle ligne nouvelle ligne de métro",
        "nouvelle ligne à la ligne-test",
    ] {
        assert_eq!(render(input, &rules), input, "{input}");
    }
    assert_eq!(
        render("nouvelle ligne nouveau paragraphe à la ligne", &rules),
        "\n\n\n\n"
    );
    assert_eq!(
        render("nouvelle ligne ouvrez la parenthèse oui", &rules),
        "\n(oui"
    );
    // A command cut by a personal rule is not a command either.
    rules.expressions = vec![expression("ligne magique", "!")];
    assert_eq!(
        render("nouvelle ligne à la ligne magique", &rules),
        "nouvelle ligne à la !"
    );
}

#[test]
fn spoken_breaks_see_the_end_of_a_personal_replacement() {
    let rules = TextRules {
        expressions: vec![expression("mon merci", "Merci.")],
        lexicon: vec![entry("salut", "Salut !"), entry("allé", "parti")],
        ..natural(Language::French)
    };
    assert_eq!(
        render("mon merci point à la ligne suite", &rules),
        "Merci.\nSuite"
    );
    assert_eq!(
        render("mon merci, point à la ligne suite", &rules),
        "Merci.\nSuite"
    );
    assert_eq!(
        render("salut nouvelle ligne, suite", &rules),
        "Salut !\nSuite"
    );
    // An ordinary replaced word is neither a stop nor a boundary.
    assert_eq!(
        render("il est allé point à la ligne suite", &rules),
        "Il est parti.\nSuite"
    );
    assert_eq!(
        render("il est allé à la ligne suivante", &rules),
        "Il est parti à la ligne suivante"
    );
}

#[test]
fn personal_rules_never_rewrite_a_part_of_a_technical_span() {
    let rules = TextRules {
        options: options(false, false, false),
        expressions: vec![
            expression("contact", "Écrivez-moi !"),
            expression("modèle 2", "Deuxième modèle"),
        ],
        lexicon: vec![
            entry("dev", "développement"),
            entry("mon-site", "Mon Site"),
            entry("sambler.com", "sambler.app"),
            entry("projet", "Projet"),
        ],
        ..TextRules::default()
    };
    for input in [
        "https://mon-site.fr/contact",
        "https://example.com/dev",
        "`dev`",
        "`contact`",
        "dev@example.com",
        "contact@example.com",
        "src/dev/contact.rs",
        r"C:\projet\dev",
        "voir https://mon-site.fr/contact et `npm run dev` ici",
    ] {
        assert_eq!(render(input, &rules), input, "{input}");
    }
    // Whole spans, spans inside a trigger and ordinary prose still match.
    assert_eq!(render("va sur sambler.com", &rules), "va sur sambler.app");
    assert_eq!(render("prends modèle 2", &rules), "prends Deuxième modèle");
    assert_eq!(
        render("le dev de https://example.com/dev, projet", &rules),
        "le développement de https://example.com/dev, Projet"
    );
    assert_eq!(render("contact.", &rules), "Écrivez-moi !");
}

#[test]
fn validation_bounds_the_fields_of_disabled_rules_too() {
    let mut heard = entry(&"a".repeat(MAX_MATCH_CHARS + 1), "ok");
    heard.enabled = false;
    let mut long = expression("", &"c".repeat(MAX_EXPRESSION_TEXT_CHARS + 1));
    long.enabled = false;
    let conflicts = validate_rules(&[heard], &[long]);
    // Lengths only: an unfinished disabled rule is not a semantic conflict.
    assert_eq!(conflicts.len(), 2);
    assert!(
        conflicts
            .iter()
            .all(|c| c.reason == RuleConflictReason::FieldTooLong)
    );
}

#[test]
fn dotless_clock_abbreviations_end_the_sentence() {
    let rules = natural(Language::English);
    assert_eq!(
        render("see you at 2 pm. next week", &rules),
        "See you at 2 pm. Next week"
    );
    assert_eq!(render("up at 3 am. again", &rules), "Up at 3 am. Again");
    for dotted in ["2 p.m.", "3 a.m.", "2 p. m."] {
        let input = format!("See you at {dotted} next week");
        assert_eq!(render(&input, &rules), input);
    }
}

#[test]
fn auto_language_runs_english_commands_on_short_takes() {
    let rules = natural(Language::Auto);
    assert_eq!(render("Open quote test close quote", &rules), "\"Test\"");
    assert_eq!(render("My car broke !", &rules), "My car broke!");
}

#[test]
fn an_ordinal_does_not_end_the_sentence_where_it_is_written_with_a_stop() {
    for (language, input, expected) in [
        (Language::German, "am 3. mai um 9 uhr", "Am 3. mai um 9 uhr"),
        (Language::Danish, "den 3. maj kl. 9", "Den 3. maj kl. 9"),
        (Language::Norwegian, "den 3. mai kl. 9", "Den 3. mai kl. 9"),
        (Language::Czech, "dne 3. května v 9", "Dne 3. května v 9"),
        (Language::Polish, "dnia 3. maja o 9", "Dnia 3. maja o 9"),
        (
            Language::Finnish,
            "tulen 3. toukokuuta",
            "Tulen 3. toukokuuta",
        ),
        (Language::Hungarian, "május 3. napján", "Május 3. napján"),
        (Language::Turkish, "bugün 3. gün", "Bugün 3. gün"),
        // A number ends a sentence elsewhere.
        (Language::French, "il y en a 3. merci", "Il y en a 3. Merci"),
        (
            Language::English,
            "there are 3. thanks",
            "There are 3. Thanks",
        ),
    ] {
        assert_eq!(render(input, &natural(language)), expected);
    }
    // The next sentence still gets its capital, in all of them.
    for language in [
        Language::German,
        Language::Danish,
        Language::Norwegian,
        Language::Czech,
        Language::Polish,
        Language::Finnish,
        Language::Hungarian,
        Language::Turkish,
    ] {
        assert_eq!(
            render("test 3. gamma. beta! gamma", &natural(language)),
            "Test 3. gamma. Beta! Gamma"
        );
    }
}

#[test]
fn abbreviations_of_each_language_do_not_end_the_sentence() {
    for (language, abbreviations) in [
        (
            Language::German,
            "ca. bzw. z.B. d.h. u.a. etc. usw. inkl. zzgl. Nr. Str. Tel. Dr. Prof.",
        ),
        (Language::Norwegian, "kl. ca. f.eks. bl.a. osv. nr. kr."),
        (Language::Danish, "kl. ca. f.eks. bl.a. osv. nr. kr."),
        (Language::Czech, "např. tj. tzn. atd. apod. č. str."),
        (Language::Polish, "np. tzn. itd. itp. ok. ul. nr. r."),
        (Language::Russian, "г. гг. т.д. т.п. др. ул. д. руб. тыс."),
        (
            Language::French,
            "tél. av. bd. env. ex. fig. p. pp. vol. ch. art. al. cf. etc.",
        ),
        (
            Language::English,
            "approx. fig. nos. vol. ch. sec. dept. est. min. max. vs. etc. e.g. i.e. Dr. Mr. \
             Mrs. Ms. Prof. St. Jr. Sr.",
        ),
    ] {
        for abbreviation in abbreviations.split(' ') {
            let input = format!("Omega {abbreviation} beta. Gamma");
            assert_eq!(render(&input, &natural(language)), input, "{language:?}");
            let lower = format!("Omega {abbreviation} beta. gamma");
            assert_eq!(render(&lower, &natural(language)), input, "{language:?}");
        }
    }
    let english = natural(Language::English);
    assert_eq!(render("see no. 5 below", &english), "See no. 5 below");
    assert_eq!(
        render("he said no. then left", &english),
        "He said no. Then left"
    );
    // Only in their own language, and only as a whole word.
    assert_eq!(
        render("tout est ok. merci", &natural(Language::French)),
        "Tout est ok. Merci"
    );
    assert_eq!(
        render("take the bar. then go", &english),
        "Take the bar. Then go"
    );
    assert_eq!(
        render("bei uns im büro. danach", &natural(Language::German)),
        "Bei uns im büro. Danach"
    );
}

#[test]
fn the_dutch_ij_is_capitalized_as_one_letter() {
    let dutch = natural(Language::Dutch);
    for (input, expected) in [
        ("ijs is lekker", "IJs is lekker"),
        ("goed. ijsland is mooi", "Goed. IJsland is mooi"),
        ("ik ben er", "Ik ben er"),
        ("i j", "I j"),
        ("IJs is lekker", "IJs is lekker"),
    ] {
        assert_eq!(render(input, &dutch), expected);
    }
    assert_eq!(render("ijs", &natural(Language::English)), "Ijs");
}

#[test]
fn a_new_line_of_products_is_not_a_line_break() {
    let rules = natural(Language::English);
    for input in [
        "The brand new line, launched today.",
        "Their whole new line, launched today, sells.",
        "The entire new line, launched today.",
        "We sell all new line, launched today.",
        "We sell these new line, launched today.",
        "We sell those new line, launched today.",
    ] {
        assert_eq!(render(input, &rules), input);
    }
    assert_eq!(render("hello new line, world", &rules), "Hello\nWorld");
}
