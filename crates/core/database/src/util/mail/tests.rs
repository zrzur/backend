use super::*;

/// `key` in `language` with every placeholder, row, button and reference given
fn full(key: &str, language: &str) -> Mail {
    let mut mail = Mail::new(key, language)
        .button_url("https://app.zrzur.com/x")
        .reference("ZR-ABCD1234", 1_803_859_200_000)
        .about("A person decided.");
    for name in placeholders(key) {
        mail = mail.var(&name, format!("value-of-{name}"));
    }
    for (id, _) in &texts("en").mails[key].rows {
        mail = mail.row(id, format!("row-{id}"));
    }
    mail
}

fn placeholder_names(text: &str) -> Vec<String> {
    let mut found: Vec<String> = text
        .split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}').map(|(name, _)| name.to_string()))
        .collect();
    found.sort();
    found
}

#[test]
fn every_email_is_written_in_every_language_with_the_same_placeholders() {
    let en = texts("en");
    for language in LANGUAGES {
        let file = &TEXTS[language];
        let mut keys: Vec<_> = file.mails.keys().cloned().collect();
        keys.sort();
        let mut expected: Vec<String> = KEYS.iter().map(|k| k.to_string()).collect();
        expected.sort();
        assert_eq!(keys, expected, "{language}: emails differ from KEYS");
        let mut shared: Vec<_> = file.shared.keys().collect();
        let mut base: Vec<_> = en.shared.keys().collect();
        shared.sort();
        base.sort();
        assert_eq!(shared, base, "{language}: shared sentences differ");
        assert_eq!(file.months.len(), 12, "{language}");
        for (key, entry) in &en.mails {
            let other = &file.mails[key];
            for (field, a, b) in [
                ("subject", &entry.subject, &other.subject),
                ("preheader", &entry.preheader, &other.preheader),
                ("heading", &entry.heading, &other.heading),
            ] {
                assert_eq!(placeholder_names(a), placeholder_names(b), "{language} {key} {field}");
            }
            assert_eq!(entry.body.len(), other.body.len(), "{language} {key} body");
            assert_eq!(entry.body2.len(), other.body2.len(), "{language} {key} body2");
            for (a, b) in entry.body.iter().zip(&other.body).chain(entry.body2.iter().zip(&other.body2)) {
                assert_eq!(placeholder_names(a), placeholder_names(b), "{language} {key}: {b}");
            }
            let ids = |e: &Entry| e.rows.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
            assert_eq!(ids(entry), ids(other), "{language} {key} rows");
            assert_eq!(entry.button.is_some(), other.button.is_some(), "{language} {key} button");
            assert_eq!(entry.after.is_some(), other.after.is_some(), "{language} {key} after");
            for text in other.body.iter().chain(&other.body2).chain(other.after.iter()) {
                // the only markup a text may carry
                let markup = text.replace("<b>", "").replace("</b>", "");
                assert!(!markup.contains('<') && !markup.contains('>'), "{language} {key}: {text}");
            }
        }
        for (key, text) in &en.shared {
            assert_eq!(placeholder_names(text), placeholder_names(&file.shared[key]), "{language} shared {key}");
        }
    }
}

#[test]
fn every_email_renders_in_every_language_with_nothing_left_unfilled() {
    for language in LANGUAGES {
        for key in KEYS {
            let rendered = full(key, language).render();
            for (part, text) in [("subject", &rendered.subject), ("html", &rendered.html), ("text", &rendered.text)] {
                // CSS braces are the only ones the HTML may have
                let checked = text.replace("{ margin:0; padding:0; }", "").replace("{ .card { padding:28px 22px !important; } .wrap { padding:16px 8px !important; } }", "");
                assert!(!checked.contains('{') && !checked.contains('}'), "{language} {key} {part}: {checked}");
            }
            assert!(!rendered.subject.is_empty() || *key == "message", "{language} {key}");
            assert!(rendered.html.starts_with("<!DOCTYPE html>"), "{language} {key}");
            assert!(rendered.text.ends_with('\n'), "{language} {key}");
        }
    }
}

#[test]
fn shared_sentences_used_by_a_text_exist() {
    for language in LANGUAGES {
        let file = &TEXTS[language];
        for (key, entry) in &file.mails {
            for text in entry.body.iter().chain(&entry.body2) {
                for name in placeholder_names(text) {
                    if let Some(shared) = name.strip_prefix('@') {
                        assert!(file.shared.contains_key(shared), "{language} {key}: {name}");
                    }
                }
            }
        }
    }
}

#[test]
fn values_are_escaped_in_html_and_left_alone_in_text() {
    let rendered = Mail::new("support-reply", "en")
        .var("name", "<script>alert(1)</script>")
        .var("subject", "Tom & \"Jerry\" <b>bold</b>")
        .quote("a <i>reply</i>\nsecond line")
        .button_url("https://app.zrzur.com/settings/support?a=1&b=2")
        .render();
    assert!(!rendered.html.contains("<script>"), "{}", rendered.html);
    assert!(rendered.html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(rendered.html.contains("Tom &amp; &quot;Jerry&quot; &lt;b&gt;bold&lt;/b&gt;"));
    assert!(rendered.html.contains("a &lt;i&gt;reply&lt;/i&gt;<br>second line"));
    assert!(rendered.html.contains("?a=1&amp;b=2"));
    assert!(!rendered.html.contains("<i>"));
    assert!(rendered.text.contains("Hi <script>alert(1)</script>,"));
    assert!(rendered.subject.contains("Tom & \"Jerry\" <b>bold</b>"));
    // a value is never read for placeholders of its own
    let tricky = Mail::new("welcome", "en").var("name", "{rules} {support}").render();
    assert!(tricky.text.contains("Welcome to Zrzur, {rules} {support}"), "{}", tricky.text);
}

#[test]
fn arabic_reads_right_to_left_and_the_others_left_to_right() {
    let ar = full("ban", "ar").render();
    assert!(ar.html.contains(r#"<html lang="ar" dir="rtl">"#));
    assert!(ar.html.contains(r#"<body style="margin:0;padding:0;background:#f3f4f7;" dir="rtl">"#));
    assert!(ar.html.contains("text-align:right;"));
    assert!(ar.html.contains("padding-right:10px;"));
    assert!(ar.html.contains("زرزور"));
    for language in ["en", "de"] {
        let mail = full("ban", language).render();
        assert!(mail.html.contains(&format!(r#"<html lang="{language}" dir="ltr">"#)), "{language}");
        assert!(!mail.html.contains("dir=\"rtl\""), "{language}");
    }
    // a locale picks the language, anything else is English
    assert_eq!(language(Some("ar-SA")), "ar");
    assert_eq!(language(Some("de_DE")), "de");
    assert_eq!(language(Some("fr")), "en");
    assert_eq!(language(None), "en");
    // an @handle stays left to right inside Arabic
    let handle = Mail::new("ban", "ar").var("username", "layla.k").render();
    assert!(handle.html.contains(r#"<b dir="ltr" style="unicode-bidi:isolate;">@layla.k</b>"#), "{}", handle.html);
}

#[test]
fn trust_and_safety_emails_are_signed_by_that_team_and_the_rest_by_the_zrzur_team() {
    for language in LANGUAGES {
        let safety = phrase(language, "sign_safety");
        let team = phrase(language, "sign_team");
        assert_ne!(safety, team);
        for key in KEYS {
            let text = full(key, language).render().text;
            if SAFETY_KEYS.contains(key) {
                assert!(text.contains(&safety), "{language} {key}");
            } else {
                assert!(text.contains(&team) && !text.contains(&safety), "{language} {key}");
            }
        }
        let html = full("ban", language).render().html;
        assert!(html.contains(&render::escape(&safety)), "{language}");
    }
    assert!(Mail::new("ban", "en").render().html.contains("The Zrzur Trust &amp; Safety team"));
    assert!(Mail::new("message", "en").from_safety().render().text.contains("The Zrzur Trust & Safety team"));
    // a public report has its own footer
    let receipt = Mail::new("report-received", "en").var("reference", "ZR-X").render();
    assert!(receipt.text.contains("because you sent a report to Zrzur"));
    assert!(!receipt.text.contains("service email about your Zrzur account"));
}

#[test]
fn the_layout_matches_the_approved_preview() {
    // the ban email of the previews, with its sample words as values
    let rendered = Mail::new("ban", "en")
        .var("name", "Layla")
        .var("username", "layla.k")
        .var("facts", "On 26 and 27 November it sent a fake “free Feather” link to 43 people in private messages.")
        .reason("reason", "Scams aren't allowed on Zrzur")
        .var("appeal", phrase("en", "appeal_by_mail"))
        .appeal_button("ZR-WBX50YXB")
        .reference("ZR-WBX50YXB", 1_795_824_000_000)
        .about("We acted after three people reported these messages.")
        .render();
    assert_eq!(rendered.subject, "Your Zrzur account has been banned");
    for part in [
        r#"<title>Your Zrzur account has been banned</title>"#,
        r#"<h1 style="margin:0 0 20px;font-family:-apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif;font-size:24px;line-height:1.3;font-weight:700;color:#0f1117;text-align:left;">Your account has been banned</h1>"#,
        r#"<p style="margin:0 0 18px;font-family:-apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif;font-size:16px;line-height:1.6;color:#2f3341;text-align:left;">Hi Layla,</p>"#,
        r#"<b dir="ltr" style="unicode-bidi:isolate;">@layla.k</b>"#,
        r#"(<a href="https://zrzur.com/legal/community-guidelines" style="color:#c8155a;text-decoration:none;">Community Guidelines</a>)."#,
        r#"<a href="mailto:support@zrzur.com?subject=Appeal%20ZR-WBX50YXB" target="_blank""#,
        r#"Reference: <span dir="ltr" style="unicode-bidi:isolate;font-family:Menlo,Consolas,monospace;color:#2f3341;">ZR-WBX50YXB</span> &nbsp;·&nbsp; 28 November 2026"#,
        r#"<b style="color:#2f3341;font-weight:600;">About this decision.</b> We acted after three people reported these messages. If you&#x27;re in the EU"#,
        r#"<div style="height:1px;line-height:1px;font-size:0;background:#e7e8ee;margin:32px 0 20px;">&nbsp;</div>"#,
    ] {
        assert!(rendered.html.contains(part), "missing {part}\n{}", rendered.html);
    }
    for part in [
        "Your account has been banned\n\nHi Layla,\n\nWe've permanently banned your Zrzur account @layla.k. On 26",
        "Scams aren't allowed on Zrzur (Community Guidelines). You can no longer sign in",
        "Appeal this decision: reply to this email or write to support@zrzur.com with your reference\n\nThe Zrzur Trust & Safety team\n\n—\nReference: ZR-WBX50YXB · 28 November 2026\n\nAbout this decision. We acted",
        "Community Guidelines: https://zrzur.com/legal/community-guidelines  ·  Terms: https://zrzur.com/legal/terms  ·  Privacy: https://zrzur.com/legal/privacy\n",
    ] {
        assert!(rendered.text.contains(part), "missing {part:?}\n{}", rendered.text);
    }
    // without a reference or an explanation there is no line under the email
    let plain = Mail::new("welcome", "en").var("name", "Maya").render();
    assert!(!plain.html.contains("margin:32px 0 20px"));
    assert!(plain.html.contains("Welcome to Zrzur, Maya"));
}

#[test]
fn rows_buttons_and_empty_parts_are_left_out_when_not_given() {
    let mail = Mail::new("receipt", "en").var("name", "Maya").row("item", "Zrzur Feather, monthly").row("amount", "$4.99");
    let rendered = mail.render();
    assert!(rendered.text.contains("Item: Zrzur Feather, monthly\nAmount: $4.99\n"));
    assert!(!rendered.text.contains("Payment method"));
    // no address for the button: no button
    assert!(!rendered.text.contains("View subscriptions"));
    // no name: a greeting without one, and a heading without one
    let anonymous = Mail::new("welcome", "en").render();
    assert!(anonymous.text.starts_with("Welcome to Zrzur\n"), "{}", anonymous.text);
    let hi = Mail::new("reset", "ar").render();
    assert!(hi.text.contains("\nمرحباً،\n"), "{}", hi.text);
    // an empty paragraph leaves no gap
    let warning = Mail::new("warning", "en").var("name", "Sami").var("facts", "").reason("reason", "").var("appeal", "").render();
    assert!(!warning.text.contains("\n\n\n"), "{}", warning.text);
}

#[test]
fn the_test_token_is_only_in_test_runs() {
    let mail = Mail::new("verify", "en").var("name", "Maya").var("email", "m@example.com").token("abc_123").button_url("https://app/x");
    let text = mail.render().text;
    assert_eq!(text.contains("[[abc_123]]"), std::env::var("TEST_DB").is_ok());
}

#[test]
fn dates_numbers_and_money_read_naturally() {
    // 2027-03-01 00:00 UTC
    let day = 1_803_859_200_000;
    assert_eq!(date("en", day), "1 March 2027");
    assert_eq!(date("ar", day), "1 مارس 2027");
    assert_eq!(date("de", day), "1. März 2027");
    // 2026-12-05 14:30 UTC
    let moment = 1_796_481_000_000;
    assert_eq!(date_time("en", moment), "5 December 2026 at 14:30 UTC");
    assert_eq!(date_time("ar", moment), "5 ديسمبر 2026 الساعة 14:30 بتوقيت UTC");
    assert_eq!(date_time_row("en", moment), "5 December 2026, 14:30 UTC");
    assert_eq!(date_short("en", moment), "5 December");
    assert_eq!(date("en", 951_782_400_000), "29 February 2000");
    assert_eq!(date("en", 0), "1 January 1970");
    assert_eq!(days("en", 7), "7 days");
    assert_eq!(days("ar", 7), "7 أيام");
    assert_eq!(days("ar", 14), "14 يوماً");
    assert_eq!(days("ar", 2), "يومين");
    assert_eq!(months("en", 1), "1 month");
    assert_eq!(number("en", 1000), "1,000");
    assert_eq!(number("de", 1_000_000), "1.000.000");
    assert_eq!(number("ar", 1000), "1000");
    assert_eq!(money("en", 499, "usd"), "$4.99");
    assert_eq!(money("ar", 499, "USD"), "4.99 دولار");
    assert_eq!(money("de", 123_456, "USD"), "1.234,56 $");
    assert_eq!(money("en", 500, "eur"), "5.00 EUR");
    assert_eq!(mask_email("maya.new@example.com"), "m•••@example.com");
}

#[test]
fn the_numbers_the_emails_state_are_the_ones_the_code_uses() {
    // the texts say 14 days to deletion and 7 days for a data copy
    assert_eq!(crate::ACCOUNT_DELETION_GRACE_DAYS, 14);
    assert_eq!(crate::DATA_EXPORT_VALID_DAYS, 7);
    for language in LANGUAGES {
        let confirm = Mail::new("deletion-confirm", language).render().text;
        assert!(confirm.contains("14"), "{language}");
        let export = Mail::new("data-export", language).render().text;
        assert!(export.contains('7'), "{language}");
    }
}

#[test]
fn a_mailto_subject_in_any_language_is_percent_encoded() {
    assert_eq!(percent_encode("Appeal ZR-WBX50YXB"), "Appeal%20ZR-WBX50YXB");
    // Arabic: each UTF-8 byte, never raw text in the link
    assert_eq!(percent_encode("طعن"), "%D8%B7%D8%B9%D9%86");
    assert_eq!(percent_encode("Einspruch für"), "Einspruch%20f%C3%BCr");
    assert_eq!(percent_encode("a&b=c?d"), "a%26b%3Dc%3Fd");
    let mail = Mail::new("ban", "ar").appeal_button("ZR-WBX50YXB");
    let url = mail.button_url.clone().unwrap();
    assert!(url.is_ascii(), "{url}");
    assert!(url.ends_with("ZR-WBX50YXB"), "{url}");
}

#[test]
fn a_link_email_carries_the_token_it_was_given() {
    // the caller gives the token as it was made, never its stored hash
    // an obviously made-up value, so secret scanners don't read it as a key
    let token = "plain-link-code-for-this-test";
    for (key, path) in [("verify", "/login/verify/"), ("reset", "/login/reset/"), ("deletion-confirm", "/login/delete/")] {
        let rendered = Mail::new(key, "en")
            .button_url(format!("https://app.zrzur.com{path}{token}"))
            .token(token)
            .render();
        let link = format!("https://app.zrzur.com{path}{token}");
        assert!(rendered.text.contains(&link), "{key}: {}", rendered.text);
        assert!(rendered.html.contains(&link), "{key}");
        assert!(!rendered.text.contains(crate::HASHED_SECRET_PREFIX), "{key}");
        assert!(!rendered.html.contains(crate::HASHED_SECRET_PREFIX), "{key}");
    }
}

#[test]
fn the_email_log_keeps_the_kinds_it_had() {
    for (key, kind) in [
        ("verify", "verify"),
        ("email-change", "verify"),
        ("reset", "reset"),
        ("reset-existing", "reset_existing"),
        ("deletion-confirm", "deletion"),
        ("suspension", "suspension"),
        ("account-change", "account_change"),
        ("team-notice", "notice"),
        ("data-export", "notice"),
        ("message", "statement"),
        ("welcome", "welcome"),
    ] {
        assert_eq!(log_kind(key), kind);
    }
}

#[test]
fn every_sample_renders_with_nothing_left_unfilled() {
    for key in KEYS {
        let rendered = sample(key, "en", "https://app.zrzur.com").render();
        for (part, text) in [("subject", &rendered.subject), ("html", &rendered.html), ("text", &rendered.text)] {
            let checked = text.replace("{ margin:0; padding:0; }", "").replace("{ .card { padding:28px 22px !important; } .wrap { padding:16px 8px !important; } }", "");
            assert!(!checked.contains('{') && !checked.contains('}'), "{key} {part}: {checked}");
        }
        if texts("en").mails[*key].button.is_some() {
            assert!(rendered.text.contains("https://app.zrzur.com/example"), "{key}");
        }
    }
}
