//! The approved layout (`.claude/email-previews/_build.py`), markup and
//! inline styles as they are there, for HTML and plain text

use super::{contact_email, Entry, Mail, TextFile, Value};

const INK: &str = "#0f1117";
const TEXT: &str = "#2f3341";
const MUTED: &str = "#6b7080";
const LINE: &str = "#e7e8ee";
const PAGE: &str = "#f3f4f7";
const BRAND: &str = "#c8155a";
const LOGO: &str = "https://zrzur.com/brand/icon-192.png";
const LEGAL: &str = "https://zrzur.com/legal/";

const FONT_LATIN: &str = "-apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif";
const FONT_ARABIC: &str = "'Segoe UI', Tahoma, 'Geeza Pro', 'Noto Sans Arabic', Arial, sans-serif";

/// One email, ready to send
#[derive(Clone, Debug)]
pub struct Rendered {
    pub subject: String,
    pub html: String,
    pub text: String,
}

/// Escape text for HTML (as Python's `html.escape`)
pub(super) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}

/// A value written by a person, for HTML: escaped, line breaks kept
fn escape_value(text: &str) -> String {
    escape(text.trim()).replace("\r\n", "\n").replace('\n', "<br>")
}

/// A text of ours, for HTML: escaped, except the `<b>` it may carry
fn escape_template(text: &str) -> String {
    escape(text).replace("&lt;b&gt;", "<b>").replace("&lt;/b&gt;", "</b>")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Html,
    Text,
}

struct Ctx<'a> {
    mail: &'a Mail,
    file: &'a TextFile,
    entry: &'a Entry,
    font: &'static str,
    align: &'static str,
    dir: &'static str,
}

impl Ctx<'_> {
    fn shared(&self, key: &str) -> String {
        self.file
            .shared
            .get(key)
            .or_else(|| super::texts(super::LANGUAGES[0]).shared.get(key))
            .cloned()
            .unwrap_or_default()
    }

    fn var(&self, name: &str) -> Option<&Value> {
        // the last value given wins
        self.mail.vars.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    fn name(&self) -> String {
        match self.var("name") {
            Some(Value::Plain(name)) | Some(Value::WithRules(name)) => name.trim().to_string(),
            None => String::new(),
        }
    }

    fn rules_name(&self) -> String {
        self.shared(self.mail.rules.key())
    }

    fn rules(&self, mode: Mode) -> String {
        match mode {
            Mode::Html => format!(
                r#"<a href="{}" style="color:{BRAND};text-decoration:none;">{}</a>"#,
                self.mail.rules.url(),
                escape(&self.rules_name())
            ),
            Mode::Text => self.rules_name(),
        }
    }

    /// Fill every placeholder of `template` in one pass: a value is put in
    /// as it is and never searched for placeholders itself
    fn fill(&self, template: &str, mode: Mode) -> String {
        let literal = |text: &str| match mode {
            Mode::Html => escape_template(text),
            Mode::Text => text.replace("<b>", "").replace("</b>", ""),
        };
        let mut out = String::new();
        let mut rest = template;
        while let Some(start) = rest.find('{') {
            let Some(length) = rest[start..].find('}') else {
                break;
            };
            let name = &rest[start + 1..start + length];
            let filled = self.placeholder(name, mode);
            out.push_str(&literal(&rest[..start]));
            match filled {
                Some(value) => out.push_str(&value),
                // unknown: left as it is (the tests look for these)
                None => out.push_str(&literal(&rest[start..start + length + 1])),
            }
            rest = &rest[start + length + 1..];
        }
        out.push_str(&literal(rest));
        out
    }

    fn placeholder(&self, name: &str, mode: Mode) -> Option<String> {
        if let Some(key) = name.strip_prefix('@') {
            let shared = self.file.shared.get(key)?;
            return Some(self.fill(shared, mode));
        }
        match name {
            "rules" => return Some(self.rules(mode)),
            "support" => {
                return Some(match mode {
                    Mode::Html => escape(&contact_email()),
                    Mode::Text => contact_email(),
                })
            }
            "hi" => {
                let name = self.name();
                return Some(if name.is_empty() {
                    self.fill(&self.shared("hi"), mode)
                } else {
                    let greeting = self.shared("hi_name");
                    let (before, after) = greeting.split_once("{name}").unwrap_or((greeting.as_str(), ""));
                    match mode {
                        Mode::Html => format!("{}{}{}", escape_template(before), escape_value(&name), escape_template(after)),
                        Mode::Text => format!("{before}{name}{after}"),
                    }
                });
            }
            _ => {}
        }
        let value = self.var(name)?;
        Some(match (value, mode) {
            (Value::Plain(text), Mode::Html) => escape_value(text),
            (Value::Plain(text), Mode::Text) => text.trim().to_string(),
            (Value::WithRules(reason), mode) => {
                let reason = reason.trim().trim_end_matches(['.', '。', '؛', ';']).trim();
                if reason.is_empty() {
                    String::new()
                } else {
                    let reason = match mode {
                        Mode::Html => escape_value(reason),
                        Mode::Text => reason.to_string(),
                    };
                    format!("{reason} ({}).", self.rules(mode))
                }
            }
        })
    }

    /// A paragraph of ours filled in, tidied; empty when nothing is left
    fn paragraph(&self, template: &str, mode: Mode) -> String {
        tidy(&self.fill(template, mode))
    }

    fn para(&self, inner: &str, size: u32, color: &str, margin: &str) -> String {
        format!(
            r#"<p style="margin:{margin};font-family:{};font-size:{size}px;line-height:1.6;color:{color};text-align:{};">{inner}</p>"#,
            self.font, self.align
        )
    }

    fn signature(&self) -> String {
        self.shared(if self.mail.safety { "sign_safety" } else { "sign_team" })
    }

    fn footer(&self) -> String {
        self.shared(if self.mail.report_footer { "footer_report" } else { "footer" })
    }

    fn links(&self) -> Vec<(String, String)> {
        [("link_guidelines", "community-guidelines"), ("link_terms", "terms"), ("link_privacy", "privacy")]
            .iter()
            .map(|(key, page)| (self.shared(key), format!("{LEGAL}{page}")))
            .collect()
    }

    fn rows(&self) -> Vec<(String, String)> {
        self.entry
            .rows
            .iter()
            .filter_map(|(id, label)| {
                self.mail
                    .rows
                    .iter()
                    .rev()
                    .find(|(row, value)| row == id && !value.trim().is_empty())
                    .map(|(_, value)| (label.clone(), value.trim().to_string()))
            })
            .collect()
    }

    fn button(&self) -> Option<(String, String)> {
        let url = self.mail.button_url.clone()?;
        let label = self.mail.button_label.clone().or_else(|| self.entry.button.clone())?;
        Some((self.fill(&label, Mode::Text), url))
    }

    fn about(&self) -> Option<String> {
        let (text, other) = self.mail.about.as_ref()?;
        let text = tidy(text);
        if text.is_empty() {
            return None;
        }
        Some(if *other {
            format!("{text} {}", self.shared("out_of_court"))
        } else {
            text
        })
    }

    fn reference_line(&self, mode: Mode) -> Option<String> {
        let (reference, at) = self.mail.reference.as_ref()?;
        let day = super::date(self.mail.language, *at);
        let label = self.shared("reference");
        Some(match mode {
            Mode::Html => format!(
                r#"{}: <span dir="ltr" style="unicode-bidi:isolate;font-family:Menlo,Consolas,monospace;color:{TEXT};">{}</span> &nbsp;·&nbsp; {}"#,
                escape(&label),
                escape(reference),
                escape(&day)
            ),
            Mode::Text => format!("{label}: {reference} · {day}"),
        })
    }

    /// Paragraphs of the body before the rows: ours, then the caller's
    fn body(&self, mode: Mode) -> Vec<String> {
        let ours = self.entry.body.iter().map(|p| self.paragraph(p, mode));
        let theirs = self.mail.paragraphs.iter().map(|p| {
            tidy(&match mode {
                Mode::Html => escape_value(p),
                Mode::Text => p.trim().to_string(),
            })
        });
        ours.chain(theirs).filter(|p| !p.is_empty()).collect()
    }

    fn body2(&self, mode: Mode) -> Vec<String> {
        self.entry.body2.iter().map(|p| self.paragraph(p, mode)).filter(|p| !p.is_empty()).collect()
    }

    fn heading(&self, mode: Mode) -> String {
        // a heading that names the person reads as the subject without a name
        let template = if self.entry.heading.contains("{name}") && self.name().is_empty() {
            &self.entry.subject
        } else {
            &self.entry.heading
        };
        tidy(&self.fill(template, mode))
    }
}

/// Bold names stand out; an `@handle` keeps reading left to right
fn style_bold(html: &str) -> String {
    html.replace("<b>@", r#"<b dir="ltr" style="unicode-bidi:isolate;">@"#)
        .replace("<b>", &format!(r#"<b style="color:{INK};">"#))
}

/// One line, no doubled spaces, no space before a full stop
fn tidy(text: &str) -> String {
    let mut out = text.trim().to_string();
    while out.contains("  ") {
        out = out.replace("  ", " ");
    }
    out.replace(" .", ".").replace(" ،", "،")
}

fn plain(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string()
}

pub(super) fn render(mail: &Mail, file: &TextFile) -> Rendered {
    let fallback = Entry::default();
    let entry = file
        .mails
        .get(&mail.key)
        .or_else(|| super::texts(super::LANGUAGES[0]).mails.get(&mail.key))
        .unwrap_or(&fallback);
    let arabic = mail.language == "ar";
    let ctx = Ctx {
        mail,
        file,
        entry,
        font: if arabic { FONT_ARABIC } else { FONT_LATIN },
        align: if arabic { "right" } else { "left" },
        dir: if arabic { "rtl" } else { "ltr" },
    };
    let subject: String = plain(&ctx.fill(&entry.subject, Mode::Text)).chars().take(200).collect();
    Rendered {
        html: html(&ctx, &subject),
        text: text(&ctx),
        subject,
    }
}

fn html(ctx: &Ctx<'_>, subject: &str) -> String {
    let (f, a, d) = (ctx.font, ctx.align, ctx.dir);
    let mut body = String::new();
    for p in ctx.body(Mode::Html) {
        body.push_str(&ctx.para(&style_bold(&p), 16, TEXT, "0 0 18px"));
    }
    let rows = ctx.rows();
    if !rows.is_empty() {
        let cells: String = rows
            .iter()
            .map(|(label, value)| {
                format!(
                    r#"<tr><td style="padding:6px 0;font-family:{f};font-size:14px;line-height:1.5;color:{MUTED};text-align:{a};width:40%;vertical-align:top;">{}</td><td style="padding:6px 0;font-family:{f};font-size:14px;line-height:1.5;color:{INK};font-weight:600;text-align:{a};vertical-align:top;"><span style="unicode-bidi:plaintext;">{}</span></td></tr>"#,
                    escape(label),
                    escape(value)
                )
            })
            .collect();
        body.push_str(&format!(
            r#"<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" dir="{d}" style="margin:0 0 20px;background:{PAGE};border-radius:8px;"><tr><td style="padding:12px 18px;"><table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" dir="{d}">{cells}</table></td></tr></table>"#
        ));
    }
    if let Some(quote) = &ctx.mail.quote {
        let side = if d == "rtl" { "right" } else { "left" };
        body.push_str(&format!(
            r#"<p style="margin:0 0 20px;padding:2px 16px;border-{side}:3px solid {LINE};font-family:{f};font-size:16px;line-height:1.6;color:{TEXT};text-align:{a};">{}</p>"#,
            escape_value(quote)
        ));
    }
    for p in ctx.body2(Mode::Html) {
        body.push_str(&ctx.para(&style_bold(&p), 16, TEXT, "0 0 18px"));
    }
    if let Some((label, href)) = ctx.button() {
        body.push_str(&format!(
            r#"<table role="presentation" cellpadding="0" cellspacing="0" border="0" style="margin:8px 0 28px;"><tr><td bgcolor="{BRAND}" style="border-radius:8px;"><a href="{}" target="_blank" style="display:inline-block;padding:12px 22px;font-family:{f};font-size:15px;font-weight:600;line-height:1.2;color:#ffffff;text-decoration:none;border-radius:8px;">{}</a></td></tr></table>"#,
            escape(&href),
            escape(&label)
        ));
    }
    if let Some(after) = &ctx.entry.after {
        let after = ctx.paragraph(after, Mode::Html);
        if !after.is_empty() {
            body.push_str(&ctx.para(&after, 14, MUTED, "0 0 18px"));
        }
    }
    body.push_str(&ctx.para(&escape(&ctx.signature()), 15, TEXT, "0 0 0"));

    let mut small = String::new();
    if let Some(line) = ctx.reference_line(Mode::Html) {
        small.push_str(&ctx.para(&line, 13, MUTED, "0 0 12px"));
    }
    if let Some(about) = ctx.about() {
        small.push_str(&ctx.para(
            &format!(
                r#"<b style="color:{TEXT};font-weight:600;">{}.</b> {}"#,
                escape(&ctx.shared("about")),
                escape(&about)
            ),
            13,
            MUTED,
            "0",
        ));
    }
    let small = if small.is_empty() {
        String::new()
    } else {
        format!(r#"<div style="height:1px;line-height:1px;font-size:0;background:{LINE};margin:32px 0 20px;">&nbsp;</div>{small}"#)
    };

    let links = ctx
        .links()
        .iter()
        .map(|(name, url)| format!(r#"<a href="{url}" style="color:{MUTED};text-decoration:underline;">{}</a>"#, escape(name)))
        .collect::<Vec<_>>()
        .join(" &nbsp;·&nbsp; ");
    let footer = format!(
        r#"<p style="margin:0 0 8px;font-family:{f};font-size:12px;line-height:1.6;color:{MUTED};text-align:center;">{}</p><p style="margin:0;font-family:{f};font-size:12px;line-height:1.6;color:{MUTED};text-align:center;">{links}</p>"#,
        escape(&ctx.footer())
    );

    let lang = ctx.mail.language;
    let title = escape(subject);
    let preheader = escape(&plain(&ctx.fill(&ctx.entry.preheader, Mode::Text)));
    let heading = ctx.heading(Mode::Html);
    let brand = escape(&ctx.shared("brand"));
    let pad = if d == "rtl" { "right" } else { "left" };
    format!(
        r##"<!DOCTYPE html>
<html lang="{lang}" dir="{d}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="x-apple-disable-message-reformatting">
<meta name="color-scheme" content="light only">
<title>{title}</title>
<style>
  body {{ margin:0; padding:0; }}
  @media (max-width:600px) {{ .card {{ padding:28px 22px !important; }} .wrap {{ padding:16px 8px !important; }} }}
</style>
</head>
<body style="margin:0;padding:0;background:{PAGE};" dir="{d}">
<div style="display:none;max-height:0;overflow:hidden;font-size:1px;line-height:1px;color:{PAGE};">{preheader}&#847;&zwnj;&nbsp;&#847;&zwnj;&nbsp;&#847;&zwnj;&nbsp;</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" bgcolor="{PAGE}" dir="{d}">
<tr><td class="wrap" align="center" style="padding:40px 16px;">
  <table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="max-width:560px;" dir="{d}">
    <tr><td class="card" bgcolor="#ffffff" style="background:#ffffff;border-radius:12px;padding:40px 44px;">
      <table role="presentation" cellpadding="0" cellspacing="0" border="0" style="margin:0 0 32px;" dir="{d}"><tr>
        <td style="vertical-align:middle;"><img src="{LOGO}" width="28" height="28" alt="" style="display:block;border:0;border-radius:7px;"></td>
        <td style="vertical-align:middle;padding-{pad}:10px;font-family:{f};font-size:18px;font-weight:700;color:{INK};">{brand}</td>
      </tr></table>
      <h1 style="margin:0 0 20px;font-family:{f};font-size:24px;line-height:1.3;font-weight:700;color:{INK};text-align:{a};">{heading}</h1>
      {body}
      {small}
    </td></tr>
    <tr><td style="padding:24px 24px 0;">{footer}</td></tr>
  </table>
</td></tr>
</table>
</body>
</html>
"##
    )
}

fn text(ctx: &Ctx<'_>) -> String {
    let mut out: Vec<String> = vec![ctx.heading(Mode::Text), String::new()];
    for p in ctx.body(Mode::Text) {
        out.push(format!("{p}\n"));
    }
    let rows = ctx.rows();
    for (label, value) in &rows {
        out.push(format!("{label}: {value}"));
    }
    if !rows.is_empty() {
        out.push(String::new());
    }
    if let Some(quote) = &ctx.mail.quote {
        out.push(format!("  {quote}"));
        out.push(String::new());
    }
    for p in ctx.body2(Mode::Text) {
        out.push(format!("{p}\n"));
    }
    if let Some((label, href)) = ctx.button() {
        if href.starts_with("mailto:") {
            // a mail button about a decision asks for the reference
            let how = if ctx.mail.reference.is_some() {
                ctx.fill(&ctx.shared("mail_how"), Mode::Text)
            } else {
                contact_email()
            };
            out.push(format!("{label}: {how}"));
        } else {
            out.push(format!("{label}: {href}"));
        }
        out.push(String::new());
    }
    if let Some(token) = &ctx.mail.token {
        if std::env::var("TEST_DB").is_ok() {
            out.push(format!("[[{token}]]"));
            out.push(String::new());
        }
    }
    if let Some(after) = &ctx.entry.after {
        let after = ctx.paragraph(after, Mode::Text);
        if !after.is_empty() {
            out.push(after);
            out.push(String::new());
        }
    }
    out.push(ctx.signature());
    if let Some(line) = ctx.reference_line(Mode::Text) {
        out.push(String::new());
        out.push("—".to_string());
        out.push(line);
    }
    if let Some(about) = ctx.about() {
        out.push(String::new());
        out.push(format!("{}. {about}", ctx.shared("about")));
    }
    out.push(String::new());
    out.push(ctx.footer());
    out.push(
        ctx.links()
            .iter()
            .map(|(name, url)| format!("{name}: {url}"))
            .collect::<Vec<_>>()
            .join("  ·  "),
    );
    out.join("\n") + "\n"
}
