//! Desk reviews (area `review`, command `/desk-review`): Discover
//! requests, bot verification, designs, plugins, creators, the word list,
//! badges and the official mark. Every change makes a confirmation card at
//! `/run` and runs on confirmation through the console's own core, with
//! its rules and records. A fresh code wherever the console steps up, and
//! for removals from Discover, taking a design down, plugin revocations
//! and removals, revoking a creator and every change of the official mark.
//!
//! The console's design file proxy is not offered: it needs the console's
//! own session headers, so a bot could never open its links. The design
//! review card shows the design's name, kind and creator instead.

use futures::future::BoxFuture;
use revolt_database::{
    AuditOutcome, BadgeGrantRule, BotVerificationStatus, Database, DiscoverRequestType, PluginRisk,
    StaffPermission, User, is_seeded_official, record_platform_audit,
};
use revolt_models::v0::{
    CommandOptionType, DataDiscoverDecision, DataPlatformWord, GatewayIntents,
    InteractionDataOption, InteractionOptionValue,
};
use revolt_result::{Result, create_error};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::super::badges::{DataBadgeChange, grant_core, revoke_core};
use super::super::bots::{
    DataUnverify, DataVerificationDecision, decide_verification_core, unverify_core,
};
use super::super::creators::{DataCreatorChange, change_core};
use super::super::discover::decide_core;
use super::super::official::{
    DataOfficialProposal, DataOfficialRefusal, confirm_core, direct_core, propose_core, refuse_core,
    status_of,
};
use super::super::owner_grant::{
    DataOwnerGrantProposal, DataOwnerGrantRefusal, confirm_owner_grant, confirmation_checks,
    direct_checks, give_directly, pending_owner_grants, proposal_checks, propose_owner_grant,
    refusal_checks, refuse_owner_grant,
};
use super::super::review::{
    DataStaffDesignDecision, DataStaffPluginDecision, design_decide_core, plugin_decide_core,
};
use super::super::words::{DataAddWord, DataWordCheck, add_core, check_core, remove_core};
use super::super::{DataReason, StaffContext};
use super::lookup::{Show, fields};
use super::registry::{
    DeskChoice, DeskCommand, DeskGroup, DeskInput, DeskOption, Lang, Prepare, Prepared, Text,
    counted,
};
use super::view::DeskView;
use crate::routes::discover::decide::own_listing;
use crate::util::on_heap::on_heap;

const fn t(en: &'static str, ar: &'static str, de: &'static str) -> Text {
    Text { en, ar, de }
}

const fn show(key: &'static str, label: Text) -> Show {
    Show { key, label }
}

/// The name of the stored design version
const VERSION: &str = "_version";

mod w {
    use super::{Text, t};

    pub const DONE: Text = t("Done", "تم", "Erledigt");
    pub const ID: Text = t("ID", "المعرّف", "ID");
    pub const STATUS: Text = t("Status", "الحالة", "Status");
    pub const NAME: Text = t("Name", "الاسم", "Name");
    pub const USER: Text = t("User", "المستخدم", "Benutzer");
    pub const BADGE: Text = t("Badge", "الشارة", "Abzeichen");
    pub const CATEGORY: Text = t("Category", "الفئة", "Kategorie");
    pub const MATCH: Text = t("The list says", "تقول القائمة", "Die Liste sagt");
    pub const NO_MATCH: Text = t("nothing", "لا شيء", "nichts");

    pub const T_DISCOVER: Text = t(
        "Decide a Discover request",
        "البت في طلب استكشاف",
        "Discover-Anfrage entscheiden",
    );
    pub const T_VERIFY: Text = t(
        "Decide a bot verification",
        "البت في توثيق بوت",
        "Bot-Verifizierung entscheiden",
    );
    pub const T_UNVERIFY: Text = t(
        "Take a bot's mark away",
        "سحب علامة توثيق بوت",
        "Bot-Markierung entfernen",
    );
    pub const T_EDIT: Text = t(
        "Edit a bot's profile",
        "تعديل ملف بوت",
        "Bot-Profil bearbeiten",
    );
    pub const T_DESIGN: Text = t("Review a design", "مراجعة تصميم", "Design prüfen");
    pub const T_PLUGIN: Text = t("Review a plugin", "مراجعة إضافة", "Plugin prüfen");
    pub const T_CREATOR: Text = t("Change a creator", "تغيير حالة مبدع", "Creator ändern");
    pub const T_WORD_ADD: Text = t(
        "Add to the word list",
        "إضافة إلى قائمة الكلمات",
        "Zur Wortliste hinzufügen",
    );
    pub const T_WORD_REMOVE: Text = t(
        "Remove from the word list",
        "حذف من قائمة الكلمات",
        "Aus der Wortliste entfernen",
    );
    pub const T_WORD_CHECK: Text = t("Word list check", "فحص قائمة الكلمات", "Wortlistenprüfung");
    pub const T_BADGE_GIVE: Text = t("Give a badge", "منح شارة", "Abzeichen vergeben");
    pub const T_BADGE_REMOVE: Text = t("Take a badge away", "سحب شارة", "Abzeichen entziehen");
    pub const T_PROPOSE: Text = t(
        "Propose the official mark",
        "اقتراح العلامة الرسمية",
        "Offizielle Markierung vorschlagen",
    );
    pub const T_CONFIRM: Text = t(
        "Confirm an official mark proposal",
        "تأكيد اقتراح العلامة الرسمية",
        "Vorschlag bestätigen",
    );
    pub const T_REFUSE: Text = t(
        "Refuse an official mark proposal",
        "رفض اقتراح العلامة الرسمية",
        "Vorschlag ablehnen",
    );

    pub const DISCOVER: Text = t(
        "Decides the Discover request of {kind} {name} ({id}): {decision}.",
        "يبت في طلب الاستكشاف لـ{kind} {name} ({id}): {decision}.",
        "Entscheidet die Discover-Anfrage von {kind} {name} ({id}): {decision}.",
    );
    pub const FEATURED: Text = t("Featured: {on}", "مميّز: {on}", "Hervorgehoben: {on}");
    pub const OWNER_READS: Text = t(
        "The owner reads: {reason}",
        "يقرأ المالك: {reason}",
        "Die Besitzer lesen: {reason}",
    );
    pub const VERIFY: Text = t(
        "Decides the verification request {id} of the bot {bot} ({bot_id}), owned by {owner}: {decision}.",
        "يبت في طلب التوثيق {id} للبوت {bot} ({bot_id}) الذي يملكه {owner}: {decision}.",
        "Entscheidet die Verifizierungsanfrage {id} des Bots {bot} ({bot_id}) von {owner}: {decision}.",
    );
    pub const UNVERIFY: Text = t(
        "Takes the verified mark away from the bot {bot} ({id}), owned by {owner}; the owner is told.",
        "يسحب علامة التوثيق من البوت {bot} ({id}) الذي يملكه {owner}؛ ويُبلَّغ المالك.",
        "Entfernt die Verifizierung des Bots {bot} ({id}) von {owner}; die Besitzer werden informiert.",
    );
    pub const EDIT: Text = t(
        "Changes the profile of the bot {bot} ({id}).",
        "يغيّر الملف الشخصي للبوت {bot} ({id}).",
        "Ändert das Profil des Bots {bot} ({id}).",
    );
    pub const EDIT_NAME: Text = t(
        "Name: {before} becomes {after}",
        "الاسم: {before} يصبح {after}",
        "Name: aus {before} wird {after}",
    );
    pub const EDIT_DESCRIPTION: Text = t(
        "Description ({length} characters): {start}",
        "الوصف (عدد الأحرف {length}): {start}",
        "Beschreibung ({length} Zeichen): {start}",
    );
    pub const EDIT_LINKS: Text = t("Links: {links}", "الروابط: {links}", "Links: {links}");
    pub const EDIT_PRIVACY: Text = t(
        "Privacy policy: {link}",
        "سياسة الخصوصية: {link}",
        "Datenschutzerklärung: {link}",
    );
    pub const EDIT_TERMS: Text = t(
        "Terms of service: {link}",
        "شروط الخدمة: {link}",
        "Nutzungsbedingungen: {link}",
    );
    pub const DESIGN: Text = t(
        "Decides the design {name} ({kind}, {id}) by {creator}: {decision}.",
        "يبت في التصميم {name} ({kind}، {id}) من {creator}: {decision}.",
        "Entscheidet das Design {name} ({kind}, {id}) von {creator}: {decision}.",
    );
    pub const CREATOR_READS: Text = t(
        "The creator reads: {reason}",
        "يقرأ المبدع: {reason}",
        "Die Creator lesen: {reason}",
    );
    pub const PLUGIN_RELEASE: Text = t(
        "Decides the release {version} ({id}) of the plugin {name} by {publisher}, risk {risk}: {decision}.",
        "يبت في النسخة {version} ({id}) من الإضافة {name} للناشر {publisher}، والخطورة {risk}: {decision}.",
        "Entscheidet die Version {version} ({id}) des Plugins {name} von {publisher}, Risiko {risk}: {decision}.",
    );
    pub const PLUGIN_PLUGIN: Text = t(
        "Decides the plugin {name} ({id}), version {version}, by {publisher}: {decision}.",
        "يبت في الإضافة {name} ({id})، النسخة {version}، للناشر {publisher}: {decision}.",
        "Entscheidet das Plugin {name} ({id}), Version {version}, von {publisher}: {decision}.",
    );
    pub const PLUGIN_PUBLISHER: Text = t(
        "Decides the publisher {publisher}: {decision}.",
        "يبت في الناشر {publisher}: {decision}.",
        "Entscheidet über die Herausgeber {publisher}: {decision}.",
    );
    pub const RISK_LOW: Text = t("low", "منخفضة", "niedrig");
    pub const RISK_MEDIUM: Text = t("medium", "متوسطة", "mittel");
    pub const RISK_HIGH: Text = t("high", "عالية", "hoch");
    pub const INTENTS: Text = t(
        "It asks for the privileged intents {intents}; approving grants them.",
        "يطلب صلاحيات البوابة المميّزة: {intents}؛ والقبول يمنحها.",
        "Er fragt nach den privilegierten Intents {intents}; die Annahme gewährt sie.",
    );
    pub const MESSAGE_CONTENT: Text = t("message content", "محتوى الرسائل", "Nachrichteninhalte");
    pub const SERVER_MEMBERS: Text = t("server members", "أعضاء السيرفرات", "Servermitglieder");
    pub const PRESENCE: Text = t("presence", "حالة الاتصال", "Online-Status");
    pub const DECORATION: Text = t(
        "avatar decoration",
        "زخرفة الصورة الرمزية",
        "Avatar-Dekoration",
    );
    pub const NAMEPLATE: Text = t("nameplate", "لوحة الاسم", "Namensschild");
    pub const EFFECT: Text = t("profile effect", "تأثير الملف الشخصي", "Profileffekt");
    pub const FRAME: Text = t("profile frame", "إطار الملف الشخصي", "Profilrahmen");
    pub const T_APPROVE_WAITING: Text = t(
        "Approve every waiting Discover request",
        "قبول كل طلبات الاستكشاف المنتظرة",
        "Alle wartenden Discover-Anfragen annehmen",
    );
    pub const APPROVE_WAITING: Text = t(
        "Approves {requests} waiting for Discover ({servers}, {bots}), one by one as a single approval does: each is listed and its owner is told.",
        "يقبل طلبات الاستكشاف المنتظرة واحدًا تلو الآخر كما في القبول المفرد (الطلبات: {requests}، السيرفرات: {servers}، البوتات: {bots}): يُدرج كل منها ويُبلَّغ مالكه.",
        "Nimmt {requests} an, die auf Discover warten ({servers}, {bots}), eine nach der anderen wie bei einer einzelnen Annahme: jede wird gelistet und die Besitzer werden informiert.",
    );
    pub const APPROVE_CAP: Text = t(
        "At most {max} requests per press.",
        "بحد أقصى {max} طلبًا في كل ضغطة.",
        "Höchstens {max} Anfragen pro Bestätigung.",
    );
    pub const APPROVE_MORE: Text = t(
        "{n} more stay waiting for the next press.",
        "ويبقى {n} من الطلبات الأخرى بانتظار الضغطة التالية.",
        "{n} weitere warten auf die nächste Bestätigung.",
    );
    pub const APPROVE_OWN: Text = t(
        "Your own listings are left out: {n}.",
        "تُستثنى إدراجاتك أنت: {n}.",
        "Deine eigenen Einträge bleiben außen vor: {n}.",
    );
    pub const APPROVED: Text = t("Approved", "مقبولة", "Angenommen");
    pub const SKIPPED: Text = t(
        "Skipped (no longer waiting)",
        "متجاوزة (لم تعد منتظرة)",
        "Übersprungen (wartet nicht mehr)",
    );
    pub const NOTHING_WAITING: &str = "no Discover request is waiting";
    /// Zrzur Desk's own rule, stricter than the console
    pub const ABOUT_YOURSELF: &str = "a decision about yourself";
    pub const REASON: Text = t("Reason: {reason}", "السبب: {reason}", "Grund: {reason}");
    pub const HIGH_RISK: Text = t(
        "A high-risk release is approved knowingly.",
        "تُعتمد نسخة عالية الخطورة عن علم.",
        "Eine Version mit hohem Risiko wird bewusst freigegeben.",
    );
    pub const VERIFY_PUBLISHER: Text = t(
        "The publisher is marked verified too.",
        "ويُوثَّق الناشر أيضًا.",
        "Die Herausgeber werden auch verifiziert.",
    );
    pub const CREATOR: Text = t(
        "Changes the creator {user}: {action}; they are told the reason: {reason}",
        "يغيّر حالة المبدع {user}: {action}؛ ويُبلَّغ بالسبب: {reason}",
        "Ändert die Creator-Person {user}: {action}; sie erfährt den Grund: {reason}",
    );
    pub const WORD_ADD: Text = t(
        "Adds \"{pattern}\" to the word list as {kind} ({category}).",
        "يضيف «{pattern}» إلى قائمة الكلمات بصفة {kind} ({category}).",
        "Fügt „{pattern}“ der Wortliste als {kind} hinzu ({category}).",
    );
    pub const BLOCKED: Text = t("blocked", "محظورة", "gesperrt");
    pub const ALLOWED: Text = t("allowed", "مسموحة", "erlaubt");
    pub const WORD_REMOVE: Text = t(
        "Removes \"{pattern}\" ({id}) from the word list.",
        "يحذف «{pattern}» ({id}) من قائمة الكلمات.",
        "Entfernt „{pattern}“ ({id}) aus der Wortliste.",
    );
    pub const BADGE_GIVE: Text = t(
        "Gives {user} the badge {badge}; they are told.",
        "يمنح {user} شارة {badge}؛ ويُبلَّغ بذلك.",
        "Gibt {user} das Abzeichen {badge}; die Person wird informiert.",
    );
    pub const BADGE_UNTIL: Text = t("Until {time}.", "حتى {time}.", "Bis {time}.");
    pub const SECOND_PERSON: Text = t(
        "This change waits for a second staff member to approve it.",
        "ينتظر هذا التغيير موافقة عضو آخر في الإدارة.",
        "Diese Änderung wartet auf die Zustimmung eines zweiten Teammitglieds.",
    );
    pub const BADGE_REMOVE: Text = t(
        "Takes the badge {badge} away from {user}; they are told.",
        "يسحب شارة {badge} من {user}؛ ويُبلَّغ بذلك.",
        "Entzieht {user} das Abzeichen {badge}; die Person wird informiert.",
    );
    pub const PROPOSE_GIVE: Text = t(
        "Proposes giving {user} the official mark. Nothing changes until another staff member confirms within 7 days.",
        "يقترح منح {user} العلامة الرسمية. لا يتغير شيء حتى يؤكد عضو آخر في الإدارة خلال 7 أيام.",
        "Schlägt vor, {user} die offizielle Markierung zu geben. Nichts ändert sich, bis eine andere Person aus dem Team binnen 7 Tagen bestätigt.",
    );
    pub const PROPOSE_REMOVE: Text = t(
        "Proposes removing the official mark from {user}. Nothing changes until another staff member confirms within 7 days.",
        "يقترح سحب العلامة الرسمية من {user}. لا يتغير شيء حتى يؤكد عضو آخر في الإدارة خلال 7 أيام.",
        "Schlägt vor, {user} die offizielle Markierung zu entziehen. Nichts ändert sich, bis eine andere Person aus dem Team binnen 7 Tagen bestätigt.",
    );
    pub const CONFIRM_GIVE: Text = t(
        "Confirms proposal {id} by {by}: {user} gets the official mark now.",
        "يؤكد الاقتراح {id} من {by}: يحصل {user} على العلامة الرسمية الآن.",
        "Bestätigt Vorschlag {id} von {by}: {user} erhält jetzt die offizielle Markierung.",
    );
    pub const CONFIRM_REMOVE: Text = t(
        "Confirms proposal {id} by {by}: {user} loses the official mark now.",
        "يؤكد الاقتراح {id} من {by}: يفقد {user} العلامة الرسمية الآن.",
        "Bestätigt Vorschlag {id} von {by}: {user} verliert jetzt die offizielle Markierung.",
    );
    pub const REFUSE: Text = t(
        "Refuses proposal {id} by {by} about {user}; nothing changes.",
        "يرفض الاقتراح {id} من {by} بشأن {user}؛ ولا يتغير شيء.",
        "Lehnt Vorschlag {id} von {by} zu {user} ab; nichts ändert sich.",
    );
    pub const WITHDRAW: Text = t(
        "Withdraws your own proposal {id} about {user}; nothing changes.",
        "يسحب اقتراحك {id} بشأن {user}؛ ولا يتغير شيء.",
        "Zieht deinen Vorschlag {id} zu {user} zurück; nichts ändert sich.",
    );
    pub const T_GRANT_PROPOSE: Text = t(
        "Propose an owner grant",
        "اقتراح منح من المالك",
        "Owner-Vergabe vorschlagen",
    );
    pub const T_GRANT_CONFIRM: Text = t(
        "Confirm an owner grant",
        "تأكيد منح من المالك",
        "Owner-Vergabe bestätigen",
    );
    pub const T_GRANT_REFUSE: Text = t(
        "Refuse an owner grant",
        "رفض منح من المالك",
        "Owner-Vergabe ablehnen",
    );
    pub const T_GRANTS_PENDING: Text = t(
        "Owner grants waiting",
        "منح المالك المنتظرة",
        "Wartende Owner-Vergaben",
    );
    pub const GRANT_PROPOSE: Text = t(
        "Proposes giving {user} the badge {badge} without its program record. Nothing changes until the other owner confirms within 7 days; they are told then.",
        "يقترح منح {user} شارة {badge} دون سجل البرنامج. لا يتغير شيء حتى يؤكد المالك الآخر خلال 7 أيام؛ ويُبلَّغ حينها.",
        "Schlägt vor, {user} das Abzeichen {badge} ohne den Programmnachweis zu geben. Nichts ändert sich, bis der andere Owner binnen 7 Tagen bestätigt; dann wird die Person informiert.",
    );
    pub const T_OFFICIAL_DIRECT: Text = t(
        "The official mark, now",
        "العلامة الرسمية، الآن",
        "Die offizielle Markierung, jetzt",
    );
    pub const OFFICIAL_DIRECT: Text = t(
        "At once, by you alone: no second person confirms (the owner and Leadership only).",
        "فوراً، منك وحدك: لا يؤكده شخص ثانٍ (المالك والقيادة فقط).",
        "Sofort, von dir allein: keine zweite Person bestätigt (nur Owner und Leitung).",
    );
    pub const T_GRANT_DIRECT: Text = t(
        "Give a program badge now",
        "منح شارة برنامج الآن",
        "Programmabzeichen jetzt geben",
    );
    pub const GRANT_DIRECT: Text = t(
        "Gives {user} the badge {badge} now, without its program record and without a second person. They are told at once.",
        "يمنح {user} شارة {badge} الآن، دون سجل البرنامج ودون شخص ثانٍ. ويُبلَّغ فوراً.",
        "Gibt {user} das Abzeichen {badge} jetzt, ohne Programmnachweis und ohne zweite Person. Die Person wird sofort informiert.",
    );
    pub const GRANT_DAYS: Text = t(
        "For {days} days from the confirmation.",
        "لمدة {days} يومًا من التأكيد.",
        "Für {days} Tage ab der Bestätigung.",
    );
    pub const GRANT_CONFIRM: Text = t(
        "Confirms owner grant {id} by {by}: {user} gets the badge {badge} now and is told.",
        "يؤكد منح المالك {id} من {by}: يحصل {user} على شارة {badge} الآن ويُبلَّغ بذلك.",
        "Bestätigt Owner-Vergabe {id} von {by}: {user} erhält jetzt das Abzeichen {badge} und wird informiert.",
    );
    pub const GRANT_REFUSE: Text = t(
        "Refuses owner grant {id} by {by} of {badge} to {user}; nothing changes.",
        "يرفض منح المالك {id} من {by} لشارة {badge} إلى {user}؛ ولا يتغير شيء.",
        "Lehnt Owner-Vergabe {id} von {by} ({badge} an {user}) ab; nichts ändert sich.",
    );
    pub const GRANT_WITHDRAW: Text = t(
        "Withdraws your own owner grant {id} of {badge} to {user}; nothing changes.",
        "يسحب منحك {id} لشارة {badge} إلى {user}؛ ولا يتغير شيء.",
        "Zieht deine Owner-Vergabe {id} ({badge} an {user}) zurück; nichts ändert sich.",
    );
    pub const GRANT_ROW: Text = t(
        "{id} · {badge} for {user} · by {by} · until {time}",
        "{id} · {badge} لـ{user} · من {by} · حتى {time}",
        "{id} · {badge} für {user} · von {by} · bis {time}",
    );
    pub const WAITING: Text = t("Waiting", "المنتظرة", "Wartend");
}

// ---- helpers ----

fn handle(user: &User) -> String {
    revolt_models::v0::user_handle(&user.username, &user.discriminator)
}

async fn person(db: &Database, id: &str) -> String {
    match db.fetch_user(id).await {
        Ok(user) => super::registry::person_line(&user),
        Err(_) => id.to_string(),
    }
}

fn required(input: &DeskInput, name: &str) -> Result<String> {
    input
        .text(name)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| create_error!(InvalidOperation))
}

fn required_user(input: &DeskInput, name: &str) -> Result<String> {
    input
        .user(name)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| create_error!(InvalidOperation))
}

fn optional(input: &DeskInput, name: &str) -> Option<String> {
    input.text(name).filter(|v| !v.is_empty())
}

fn parse<T: DeserializeOwned>(name: &str) -> Result<T> {
    serde_json::from_value(Value::String(name.to_string()))
        .map_err(|_| create_error!(InvalidOperation))
}

fn json<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn named(option: &DeskOption, value: &str, lang: Lang) -> String {
    option
        .choices
        .iter()
        .find(|choice| choice.value == value)
        .map(|choice| choice.name.get(lang).to_string())
        .unwrap_or_else(|| value.to_string())
}

fn yes_no(on: bool, lang: Lang) -> &'static str {
    if on {
        t("yes", "نعم", "ja").get(lang)
    } else {
        t("no", "لا", "nein").get(lang)
    }
}

fn done(value: Value, shows: &[Show], lang: Lang) -> DeskView {
    fields(DeskView::new(w::DONE.get(lang)), &value, shows, lang)
}

fn prepared(
    target_kind: &str,
    target: &str,
    title: Text,
    lang: Lang,
    lines: Vec<String>,
) -> Prepared {
    Prepared {
        target_kind: Some(target_kind.to_string()),
        target: Some(target.to_string()),
        title: title.get(lang).to_string(),
        lines,
        ..Default::default()
    }
}

macro_rules! boxed {
    ($name:ident, $inner:ident, $out:ty) => {
        fn $name<'a>(
            db: &'a Database,
            staff: &'a StaffContext,
            input: &'a DeskInput,
        ) -> BoxFuture<'a, Result<$out>> {
            Box::pin($inner(db, staff, input))
        }
    };
}

const STATUS_DONE: &[Show] = &[
    show("@id", w::ID),
    show("/status", w::STATUS),
    show("/name", w::NAME),
];
const BADGE_DONE: &[Show] = &[show("/badge", w::BADGE), show("/status", w::STATUS)];
const OFFICIAL_DONE: &[Show] = &[
    show("/id", w::ID),
    show("/username", w::USER),
    show("/status", w::STATUS),
];
const OWNER_GRANT_DONE: &[Show] = &[
    show("/id", w::ID),
    show("/badge", w::BADGE),
    show("/username", w::USER),
    show("/status", w::STATUS),
];
const WORD_DONE: &[Show] = &[
    show("@id", w::ID),
    show("/pattern", w::NAME),
    show("/category", w::CATEGORY),
];
const CREATOR_DONE: &[Show] = &[show("/user/username", w::USER), show("/creator", w::STATUS)];

// ---- Discover ----

async fn discover_card(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    let lang = input.lang;
    let kind = required(input, "kind")?;
    let id = required(input, "id")?;
    let decision = required(input, "decision")?;
    let request_type = match kind.as_str() {
        "server" => DiscoverRequestType::Server,
        "bot" => DiscoverRequestType::Bot,
        _ => return Err(create_error!(InvalidOperation)),
    };
    // the console core's own checks, before a card is made
    if matches!(decision.as_str(), "Deny" | "Remove")
        && optional(input, "reason").is_none_or(|r| r.chars().count() < 3)
    {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::length("reason", 3, 512),
        ]));
    }
    db.fetch_discover_request_by_item_id(request_type, &id)
        .await?;
    if own_listing(db, &staff.user.id, &kind, &id).await {
        return Err(create_error!(NotPrivileged));
    }
    let name = match kind.as_str() {
        "server" => db
            .fetch_server(&id)
            .await
            .map(|s| s.name)
            .unwrap_or_default(),
        _ => db
            .fetch_user(&id)
            .await
            .map(|u| handle(&u))
            .unwrap_or_default(),
    };
    let mut lines = vec![w::DISCOVER.fill(
        lang,
        &[
            ("kind", &named(&KIND, &kind, lang)),
            ("name", &name),
            ("id", &id),
            ("decision", &named(&DECISION, &decision, lang)),
        ],
    )];
    // featured goes with an approval only
    if let Some(featured) = input.boolean("featured").filter(|_| decision == "Approve") {
        lines.push(w::FEATURED.fill(lang, &[("on", yes_no(featured, lang))]));
    }
    if let Some(reason) = optional(input, "reason") {
        lines.push(w::OWNER_READS.fill(lang, &[("reason", &reason)]));
    }
    let mut prepared = prepared(&kind, &id, w::T_DISCOVER, lang, lines);
    // taking a listing off Discover needs a fresh code
    prepared.irreversible = decision == "Remove";
    Ok(prepared)
}

async fn discover_run(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<DeskView> {
    let decision = required(input, "decision")?;
    let data = DataDiscoverDecision {
        featured: input.boolean("featured").filter(|_| decision == "Approve"),
        decision: Some(parse(&decision)?),
        reason: optional(input, "reason"),
    };
    let id = required(input, "id")?;
    let kind = required(input, "kind")?;
    on_heap(|| decide_core(db, staff, &kind, &id, data)).await?;
    Ok(DeskView::new(w::DONE.get(input.lang)).field(w::ID.get(input.lang), id))
}
async fn discover_self(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<Option<&'static str>> {
    let (kind, id) = (required(input, "kind")?, required(input, "id")?);
    Ok(own_listing(db, &staff.user.id, &kind, &id)
        .await
        .then_some(w::ABOUT_YOURSELF))
}

/// Zrzur Desk's own rule: no change about yourself (creator, badges)
async fn user_self(
    _: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<Option<&'static str>> {
    Ok(
        (input.user("user").as_deref() == Some(staff.user.id.as_str()))
            .then_some(w::ABOUT_YOURSELF),
    )
}

boxed!(discover_decide_card, discover_card, Prepared);
boxed!(discover_decide_verify, discover_self, Option<&'static str>);
boxed!(about_yourself_verify, user_self, Option<&'static str>);
boxed!(discover_decide, discover_run, DeskView);

// ---- every waiting Discover request ----

/// Most requests one confirmation approves
pub(super) const APPROVE_MAX: usize = 50;
/// The requests the card counted, `server:<id>` or `bot:<id>`, comma
/// separated: the confirmation approves only those, if still waiting
const ITEMS: &str = "_items";

fn listing_kind(kind: &DiscoverRequestType) -> &'static str {
    match kind {
        DiscoverRequestType::Server => "server",
        DiscoverRequestType::Bot => "bot",
    }
}

/// Pending or under review: what a single approval decides
fn still_waiting(status: &revolt_database::DiscoverRequestStatus) -> bool {
    matches!(
        status,
        revolt_database::DiscoverRequestStatus::Pending
            | revolt_database::DiscoverRequestStatus::UnderReview
    )
}

/// The waiting requests of a kind (`server`, `bot`, `both`)
struct WaitingRequests {
    /// (kind, id), oldest filing first, at most [`APPROVE_MAX`]
    items: Vec<(&'static str, String)>,
    /// The presser's own listings, left out
    own: usize,
    /// Waiting beyond the cap
    more: usize,
}

async fn waiting_requests(
    db: &Database,
    staff: &StaffContext,
    kind: &str,
) -> Result<WaitingRequests> {
    let mut open = db.fetch_open_discover_requests().await?;
    open.sort_by(|a, b| {
        (a.submitted_at.unwrap_or(0), &a.request_id)
            .cmp(&(b.submitted_at.unwrap_or(0), &b.request_id))
    });
    let mut found = WaitingRequests {
        items: Vec::new(),
        own: 0,
        more: 0,
    };
    for request in open {
        let word = listing_kind(&request.request_type);
        if kind != "both" && kind != word {
            continue;
        }
        if found.items.len() >= APPROVE_MAX {
            found.more += 1;
            continue;
        }
        // items deleted since they were filed are skipped, as in the queue
        let owner = match word {
            "server" => db.fetch_server(&request.request_id).await.map(|s| s.owner),
            _ => db.fetch_bot(&request.request_id).await.map(|b| b.owner),
        };
        match owner {
            Ok(owner) if owner == staff.user.id => found.own += 1,
            Ok(_) => found.items.push((word, request.request_id)),
            Err(_) => {}
        }
    }
    Ok(found)
}

fn waiting_kind(input: &DeskInput) -> Result<String> {
    let kind = optional(input, "kind").unwrap_or_else(|| "both".to_string());
    if matches!(kind.as_str(), "server" | "bot" | "both") {
        Ok(kind)
    } else {
        Err(create_error!(InvalidOperation))
    }
}

async fn approve_waiting_card_inner(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<Prepared> {
    let lang = input.lang;
    let kind = waiting_kind(input)?;
    let found = waiting_requests(db, staff, &kind).await?;
    if found.items.is_empty() {
        return Err(create_error!(FailedValidation {
            error: w::NOTHING_WAITING.to_string()
        }));
    }
    let servers = found.items.iter().filter(|(k, _)| *k == "server").count();
    let bots = found.items.len() - servers;
    let mut lines = vec![
        w::APPROVE_WAITING.fill(
            lang,
            &[
                (
                    "requests",
                    &counted(
                        lang,
                        &found.items.len().to_string(),
                        ("request", "Anfrage"),
                        ("requests", "Anfragen"),
                    ),
                ),
                (
                    "servers",
                    &counted(
                        lang,
                        &servers.to_string(),
                        ("server", "Server"),
                        ("servers", "Server"),
                    ),
                ),
                (
                    "bots",
                    &counted(lang, &bots.to_string(), ("bot", "Bot"), ("bots", "Bots")),
                ),
            ],
        ),
        w::APPROVE_CAP.fill(lang, &[("max", &APPROVE_MAX.to_string())]),
    ];
    if found.more > 0 {
        lines.push(w::APPROVE_MORE.fill(lang, &[("n", &found.more.to_string())]));
    }
    if found.own > 0 {
        lines.push(w::APPROVE_OWN.fill(lang, &[("n", &found.own.to_string())]));
    }
    if let Some(note) = optional(input, "note") {
        lines.push(w::OWNER_READS.fill(lang, &[("reason", &note)]));
    }
    let items = found
        .items
        .iter()
        .map(|(kind, id)| format!("{kind}:{id}"))
        .collect::<Vec<_>>()
        .join(",");
    let mut card = prepared("discover", &kind, w::T_APPROVE_WAITING, lang, lines);
    card.stored = vec![InteractionDataOption {
        name: ITEMS.to_string(),
        kind: CommandOptionType::String,
        value: Some(InteractionOptionValue::String(items)),
        options: None,
    }];
    Ok(card)
}

/// Each request on the card that still waits, approved by the console's
/// own single approval (its checks, its record, the owner's message);
/// one's own listing never
async fn approve_waiting_run(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<DeskView> {
    let lang = input.lang;
    let note = optional(input, "note");
    let stored = input.text(ITEMS).unwrap_or_default();
    let (mut approved, mut skipped) = (0usize, 0usize);
    for item in stored
        .split(',')
        .filter(|item| !item.is_empty())
        .take(APPROVE_MAX)
    {
        let Some((kind, id)) = item.split_once(':') else {
            continue;
        };
        let request_type = match kind {
            "server" => DiscoverRequestType::Server,
            "bot" => DiscoverRequestType::Bot,
            _ => continue,
        };
        let waiting = db
            .fetch_discover_request_by_item_id(request_type, id)
            .await
            .is_ok_and(|request| still_waiting(&request.status));
        if !waiting || own_listing(db, &staff.user.id, kind, id).await {
            skipped += 1;
            continue;
        }
        let data = DataDiscoverDecision {
            decision: Some(revolt_models::v0::DiscoverDecision::Approve),
            reason: note.clone(),
            featured: None,
        };
        on_heap(|| decide_core(db, staff, kind, id, data)).await?;
        approved += 1;
    }
    Ok(DeskView::new(w::DONE.get(lang))
        .field(w::APPROVED.get(lang), approved.to_string())
        .field(w::SKIPPED.get(lang), skipped.to_string()))
}
boxed!(approve_waiting_card, approve_waiting_card_inner, Prepared);
boxed!(approve_waiting, approve_waiting_run, DeskView);

// ---- bot verification ----

async fn bot_names(db: &Database, bot_id: &str) -> Result<(String, String)> {
    let bot = db.fetch_bot(bot_id).await?;
    let name = db
        .fetch_user(&bot.id)
        .await
        .map(|u| handle(&u))
        .unwrap_or_default();
    Ok((name, person(db, &bot.owner).await))
}

async fn verify_card(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    let lang = input.lang;
    let id = required(input, "request")?;
    let request = db.fetch_bot_verification(&id).await?;
    let decision = required(input, "decision")?;
    // the console core's own checks, before a card is made
    if request.status != BotVerificationStatus::Pending {
        return Err(create_error!(InvalidOperation));
    }
    if decision != "approve" && optional(input, "note").is_none() {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::new("note", "required"),
        ]));
    }
    let bot = db.fetch_bot(&request.bot_id).await?;
    // nobody verifies their own bot
    if bot.owner == staff.user.id {
        return Err(create_error!(NotPrivileged));
    }
    let (name, owner) = bot_names(db, &bot.id).await?;
    let mut lines = vec![w::VERIFY.fill(
        lang,
        &[
            ("id", &id),
            ("bot", &name),
            ("bot_id", &bot.id),
            ("owner", &owner),
            ("decision", &named(&VERIFY_DECISION, &decision, lang)),
        ],
    )];
    let privileged = request.intents as u64 & GatewayIntents::PRIVILEGED;
    if privileged != 0 {
        lines.push(w::INTENTS.fill(lang, &[("intents", &intent_names(privileged, lang))]));
    }
    if let Some(note) = optional(input, "note") {
        lines.push(w::OWNER_READS.fill(lang, &[("reason", &note)]));
    }
    let mut prepared = prepared("bot", &bot.id, w::T_VERIFY, lang, lines);
    // granting privileged intents needs a fresh code
    prepared.irreversible = decision == "approve" && privileged != 0;
    Ok(prepared)
}

/// The privileged intents among `bits`, by name in `lang`
fn intent_names(bits: u64, lang: Lang) -> String {
    [
        (GatewayIntents::MESSAGE_CONTENT, w::MESSAGE_CONTENT),
        (GatewayIntents::SERVER_MEMBERS, w::SERVER_MEMBERS),
        (GatewayIntents::PRESENCE, w::PRESENCE),
    ]
    .into_iter()
    .filter(|(bit, _)| bits & bit != 0)
    .map(|(_, name)| name.get(lang))
    .collect::<Vec<_>>()
    .join(", ")
}

async fn verify_run(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<DeskView> {
    let decision = required(input, "decision")?;
    let data = DataVerificationDecision {
        approve: decision == "approve",
        changes: decision == "changes",
        note: optional(input, "note"),
    };
    let request = required(input, "request")?;
    let view = on_heap(|| decide_verification_core(db, staff, &request, data)).await?;
    Ok(done(json(&view), STATUS_DONE, input.lang))
}
boxed!(verification_decide_card, verify_card, Prepared);
boxed!(verification_decide, verify_run, DeskView);

async fn unverify_card(db: &Database, _: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    let lang = input.lang;
    let id = required(input, "bot")?;
    let (name, owner) = bot_names(db, &id).await?;
    let reason = required(input, "reason")?;
    Ok(prepared(
        "bot",
        &id,
        w::T_UNVERIFY,
        lang,
        vec![
            w::UNVERIFY.fill(lang, &[("bot", &name), ("id", &id), ("owner", &owner)]),
            w::OWNER_READS.fill(lang, &[("reason", &reason)]),
        ],
    ))
}

async fn unverify_run(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<DeskView> {
    let id = required(input, "bot")?;
    let data = DataUnverify {
        reason: required(input, "reason")?,
    };
    on_heap(|| unverify_core(db, staff, &id, data)).await?;
    Ok(DeskView::new(w::DONE.get(input.lang)).field(w::ID.get(input.lang), id))
}
boxed!(bot_unverify_card, unverify_card, Prepared);
boxed!(bot_unverify, unverify_run, DeskView);

// ---- a bot's profile ----

/// Longest description of a bot's profile, as for anyone's profile
const DESCRIPTION_MAX: usize = 2000;

/// What an edit of a bot's profile changes; `None`: stays as it is
struct BotEdit {
    bot: revolt_database::Bot,
    user: User,
    /// Empty: no description
    description: Option<String>,
    links: Option<Vec<String>>,
    name: Option<String>,
    /// Empty: no link
    privacy: Option<String>,
    terms: Option<String>,
}

/// A reviewer fixes a bot's public description and links, its shown name
/// and its privacy and terms links, before deciding or when someone misused
/// them: the same checks as anyone's own profile (clean links, the
/// platform's word list, https, no name that passes for Zrzur). Never their
/// own bot; an official bot, or one of a staff member, only by an Owner.
async fn bot_edit(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<BotEdit> {
    let bot = db.fetch_bot(&required(input, "bot")?).await?;
    let user = db.fetch_user(&bot.id).await?;
    let own = bot.owner == staff.user.id;
    let official = revolt_database::staff_deletion::is_official_bot(&bot) || user.official;
    let staff_owner = db
        .fetch_staff_grant(&bot.owner)
        .await?
        .is_some_and(|grant| grant.is_active(staff.now));
    if own || ((official || staff_owner) && !staff.is_owner().await) {
        let mut record = staff.record("staff.bot.profile.edit", Some(P::ReviewsBots));
        record.target_kind = Some("bot".to_string());
        record.target_id = Some(bot.id.clone());
        record.summary = Some(format!("owner={}", bot.owner));
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotPrivileged));
    }

    let profile = user.profile.clone().unwrap_or_default();
    // "-" takes a text away
    let given = |name: &str| {
        input
            .raw_text(name)
            .map(|v| if v.trim() == "-" { String::new() } else { v.trim().to_string() })
    };
    let description =
        given("description").filter(|d| d != profile.content.as_deref().unwrap_or_default());
    if description
        .as_ref()
        .is_some_and(|d| d.chars().count() > DESCRIPTION_MAX)
    {
        return Err(create_error!(FailedValidation {
            error: format!("the description is longer than {DESCRIPTION_MAX} characters")
        }));
    }
    let links = match given("links") {
        Some(links) => {
            let raw: Vec<String> = links.split_whitespace().map(str::to_string).collect();
            Some(crate::routes::users::profile_fields::clean_links(&raw)?)
        }
        None => None,
    }
    .filter(|links| links != &profile.links);
    let name = optional(input, "name").filter(|n| user.display_name.as_deref() != Some(n.as_str()));
    if let Some(name) = &name {
        let length = name.chars().count();
        if !(2..=32).contains(&length) || !revolt_models::v0::RE_DISPLAY_NAME.is_match(name) {
            return Err(create_error!(FailedValidation {
                error: "the name is 2 to 32 characters, on one line".to_string()
            }));
        }
        if revolt_database::passes_for_official(name) {
            return Err(create_error!(InvalidUsername));
        }
    }
    let link = |option: &str, field: &str| -> Result<Option<String>> {
        match optional(input, option).as_deref() {
            None => Ok(None),
            Some("-") => Ok(Some(String::new())),
            Some(link) => crate::routes::bots::verification::required_link(link, field).map(Some),
        }
    };
    let privacy = link("privacy", "privacy_policy_url")?.filter(|p| p != &bot.privacy_policy_url);
    let terms = link("terms", "terms_of_service_url")?.filter(|t| t != &bot.terms_of_service_url);
    for text in description
        .iter()
        .chain(links.iter().flatten())
        .chain(name.iter())
    {
        if let Some(category) = revolt_database::check_platform_words(db, text).await? {
            return Err(create_error!(ProfileTextFiltered {
                category: format!("{category:?}")
            }));
        }
    }
    Ok(BotEdit {
        bot,
        user,
        description,
        links,
        name,
        privacy,
        terms,
    })
}

async fn edit_card(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    let lang = input.lang;
    let edit = on_heap(|| bot_edit(db, staff, input)).await?;
    let shown = |value: &str| if value.is_empty() { "-".to_string() } else { value.to_string() };
    let mut lines = vec![w::EDIT.fill(
        lang,
        &[("bot", &edit.user.username), ("id", &edit.bot.id)],
    )];
    if let Some(name) = &edit.name {
        let before = edit.user.display_name.as_deref().unwrap_or(&edit.user.username);
        lines.push(w::EDIT_NAME.fill(lang, &[("before", before), ("after", name)]));
    }
    if let Some(description) = &edit.description {
        // up to 2000 characters: the card tells how long it is and how it starts
        let start: String = description.chars().take(200).collect();
        lines.push(w::EDIT_DESCRIPTION.fill(
            lang,
            &[
                ("length", &description.chars().count().to_string()),
                ("start", &shown(&start)),
            ],
        ));
    }
    if let Some(links) = &edit.links {
        lines.push(w::EDIT_LINKS.fill(lang, &[("links", &shown(&links.join(" ")))]));
    }
    if let Some(privacy) = &edit.privacy {
        lines.push(w::EDIT_PRIVACY.fill(lang, &[("link", &shown(privacy))]));
    }
    if let Some(terms) = &edit.terms {
        lines.push(w::EDIT_TERMS.fill(lang, &[("link", &shown(terms))]));
    }
    Ok(prepared("bot", &edit.bot.id, w::T_EDIT, lang, lines))
}

async fn edit_run(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<DeskView> {
    let id = on_heap(|| save_bot_edit(db, staff, input)).await?;
    Ok(DeskView::new(w::DONE.get(input.lang)).field(w::ID.get(input.lang), id))
}

/// Recorded in the platform audit log first, with what it was before
async fn save_bot_edit(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<String> {
    let BotEdit {
        mut bot,
        mut user,
        description,
        links,
        name,
        privacy,
        terms,
    } = bot_edit(db, staff, input).await?;
    let or_none = |link: &str| if link.is_empty() { "none".to_string() } else { link.to_string() };
    let mut profile = user.profile.clone().unwrap_or_default();
    let mut summary = format!(
        "desk: profile edited (before: {} chars, links {})",
        profile.content.as_deref().unwrap_or_default().chars().count(),
        or_none(&profile.links.join(" ")),
    );
    if name.is_some() {
        let before = user.display_name.as_deref().unwrap_or(&user.username);
        summary.push_str(&format!("; name (was {before})"));
    }
    if privacy.is_some() {
        summary.push_str(&format!("; privacy link (was {})", or_none(&bot.privacy_policy_url)));
    }
    if terms.is_some() {
        summary.push_str(&format!("; terms link (was {})", or_none(&bot.terms_of_service_url)));
    }
    let mut record = staff.record("staff.bot.profile.edit", Some(P::ReviewsBots));
    record.target_kind = Some("bot".to_string());
    record.target_id = Some(bot.id.clone());
    record.summary = Some(summary);
    let id = bot.id.clone();
    super::super::audited::audited(db, record, async {
        if let Some(description) = description {
            profile.content = Some(description).filter(|d| !d.is_empty());
        }
        if let Some(links) = links {
            profile.links = links;
        }
        user.update(
            db,
            revolt_database::PartialUser {
                profile: Some(profile),
                display_name: name,
                ..Default::default()
            },
            vec![],
        )
        .await?;
        if privacy.is_some() || terms.is_some() {
            bot.update(
                db,
                revolt_database::PartialBot {
                    privacy_policy_url: privacy,
                    terms_of_service_url: terms,
                    ..Default::default()
                },
                vec![],
            )
            .await?;
        }
        Ok(())
    })
    .await?;
    Ok(id)
}
boxed!(bot_edit_card, edit_card, Prepared);
boxed!(bot_edit_save, edit_run, DeskView);

// ---- designs and plugins ----

async fn design_card(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    let lang = input.lang;
    let id = required(input, "design")?;
    let item = db.fetch_community_item(&id).await?;
    // nobody decides on their own work
    if item.creator_id == staff.user.id {
        return Err(create_error!(NotPrivileged));
    }
    let action = required(input, "action")?;
    let kind = match json(&item.kind).as_str().unwrap_or_default() {
        "Decoration" => w::DECORATION.get(lang).to_string(),
        "Nameplate" => w::NAMEPLATE.get(lang).to_string(),
        "Effect" => w::EFFECT.get(lang).to_string(),
        "Frame" => w::FRAME.get(lang).to_string(),
        other => other.to_string(),
    };
    let mut lines = vec![w::DESIGN.fill(
        lang,
        &[
            ("name", &item.name),
            ("kind", &kind),
            ("id", &id),
            ("creator", &person(db, &item.creator_id).await),
            ("decision", &named(&DESIGN_ACTION, &action, lang)),
        ],
    )];
    if let Some(reason) = optional(input, "reason") {
        lines.push(w::CREATOR_READS.fill(lang, &[("reason", &reason)]));
    }
    let mut prepared = prepared("community_item", &id, w::T_DESIGN, lang, lines);
    // the design as read: changed since, the console refuses
    prepared.stored = vec![InteractionDataOption {
        name: VERSION.to_string(),
        kind: CommandOptionType::Integer,
        value: Some(InteractionOptionValue::Integer(
            json(&item)["version"].as_i64().unwrap_or_default(),
        )),
        options: None,
    }];
    Ok(prepared)
}

async fn design_run(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<DeskView> {
    let data = DataStaffDesignDecision {
        action: required(input, "action")?,
        reason: optional(input, "reason"),
        version: input
            .integer(VERSION)
            .ok_or_else(|| create_error!(InvalidOperation))?,
    };
    let design = required(input, "design")?;
    let item = on_heap(|| design_decide_core(db, staff, &design, data)).await?;
    Ok(done(json(&item), STATUS_DONE, input.lang))
}
boxed!(design_review_card, design_card, Prepared);
boxed!(design_review, design_run, DeskView);

async fn plugin_card(db: &Database, _: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    let lang = input.lang;
    let id = required(input, "id")?;
    let action = required(input, "action")?;
    let decision = named(&PLUGIN_ACTION, &action, lang);
    let target_kind = plugin_target(&action)?;
    // what the core acts on, read now: an unknown id is refused here
    let line = match target_kind {
        "plugin_release" => {
            let release = db.fetch_plugin_release(&id).await?;
            let plugin = db.fetch_plugin(&release.plugin_id).await?;
            let risk = match release.risk {
                PluginRisk::Low => w::RISK_LOW,
                PluginRisk::Medium => w::RISK_MEDIUM,
                PluginRisk::High => w::RISK_HIGH,
            };
            w::PLUGIN_RELEASE.fill(
                lang,
                &[
                    ("version", &release.version),
                    ("id", &id),
                    ("name", &plugin.name),
                    ("publisher", &person(db, &plugin.publisher_id).await),
                    ("risk", risk.get(lang)),
                    ("decision", &decision),
                ],
            )
        }
        "plugin" => {
            let plugin = db.fetch_plugin(&id).await?;
            w::PLUGIN_PLUGIN.fill(
                lang,
                &[
                    ("name", &plugin.name),
                    ("id", &id),
                    ("version", plugin.latest_version.as_deref().unwrap_or("-")),
                    ("publisher", &person(db, &plugin.publisher_id).await),
                    ("decision", &decision),
                ],
            )
        }
        _ => {
            let user = db.fetch_user(&id).await?;
            w::PLUGIN_PUBLISHER.fill(
                lang,
                &[
                    ("publisher", &super::registry::person_line(&user)),
                    ("decision", &decision),
                ],
            )
        }
    };
    let mut lines = vec![line];
    if let Some(reason) = optional(input, "reason") {
        lines.push(w::REASON.fill(lang, &[("reason", &reason)]));
    }
    if input.boolean("acknowledge_high_risk") == Some(true) {
        lines.push(w::HIGH_RISK.get(lang).to_string());
    }
    if input.boolean("verify_publisher") == Some(true) {
        lines.push(w::VERIFY_PUBLISHER.get(lang).to_string());
    }
    Ok(prepared(target_kind, &id, w::T_PLUGIN, lang, lines))
}

/// What a plugin action is about, as the console core records it: a
/// release, a plugin or a publisher
fn plugin_target(action: &str) -> Result<&'static str> {
    Ok(match action {
        "approve" | "reject" | "revoke" => "plugin_release",
        "suspend" | "reinstate" | "remove" => "plugin",
        "verify" | "suspend_publisher" | "reinstate_publisher" => "user",
        _ => return Err(create_error!(InvalidOperation)),
    })
}

async fn plugin_run(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<DeskView> {
    let data = DataStaffPluginDecision {
        action: required(input, "action")?,
        reason: optional(input, "reason"),
        verify_publisher: input.boolean("verify_publisher") == Some(true),
        acknowledge_high_risk: input.boolean("acknowledge_high_risk") == Some(true),
    };
    let id = required(input, "id")?;
    on_heap(|| plugin_decide_core(db, staff, &id, data)).await?;
    Ok(DeskView::new(w::DONE.get(input.lang)).field(w::ID.get(input.lang), id))
}
boxed!(plugin_review_card, plugin_card, Prepared);
boxed!(plugin_review, plugin_run, DeskView);

// ---- creators and words ----

async fn creator_card(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    let lang = input.lang;
    let user = required_user(input, "user")?;
    // Zrzur Desk's own rule: not about yourself
    if user == staff.user.id {
        return Err(create_error!(NotPrivileged));
    }
    let action = required(input, "action")?;
    let reason = required(input, "reason")?;
    let mut prepared = prepared(
        "user",
        &user,
        w::T_CREATOR,
        lang,
        vec![w::CREATOR.fill(
            lang,
            &[
                ("user", &person(db, &user).await),
                ("action", &named(&CREATOR_ACTION, &action, lang)),
                ("reason", &reason),
            ],
        )],
    );
    // revoking or suspending a creator needs a fresh code
    prepared.irreversible = matches!(action.as_str(), "revoke" | "suspend");
    Ok(prepared)
}

async fn creator_run(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<DeskView> {
    let data = DataCreatorChange {
        action: required(input, "action")?,
        reason: required(input, "reason")?,
    };
    let user = required_user(input, "user")?;
    let record = on_heap(|| change_core(db, staff, &user, data)).await?;
    Ok(done(json(&record), CREATOR_DONE, input.lang))
}
boxed!(creator_change_card, creator_card, Prepared);
boxed!(creator_change, creator_run, DeskView);

async fn word_add_card(_: &Database, _: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    let lang = input.lang;
    let pattern = required(input, "pattern")?;
    let allow = input.boolean("allow") == Some(true);
    let category = required(input, "category")?;
    let kind = if allow { w::ALLOWED } else { w::BLOCKED };
    Ok(prepared(
        "platform_word",
        &pattern,
        w::T_WORD_ADD,
        lang,
        vec![
            w::WORD_ADD.fill(
                lang,
                &[
                    ("pattern", &pattern),
                    ("kind", kind.get(lang)),
                    ("category", &named(&WORD_CATEGORY, &category, lang)),
                ],
            ),
            w::REASON.fill(lang, &[("reason", &required(input, "reason")?)]),
        ],
    ))
}

async fn word_add_run(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<DeskView> {
    let data = DataAddWord {
        word: DataPlatformWord {
            pattern: required(input, "pattern")?,
            category: parse(&required(input, "category")?)?,
            allow: input.boolean("allow") == Some(true),
            note: optional(input, "note"),
        },
        reason: required(input, "reason")?,
    };
    let word = add_core(db, staff, data).await?;
    Ok(done(json(&word), WORD_DONE, input.lang))
}
boxed!(words_add_card, word_add_card, Prepared);
boxed!(words_add, word_add_run, DeskView);

async fn word_remove_card(db: &Database, _: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    let lang = input.lang;
    let id = required(input, "word")?;
    let pattern = db
        .fetch_platform_words()
        .await?
        .into_iter()
        .find(|word| word.id == id)
        .map(|word| word.pattern)
        .ok_or_else(|| create_error!(NotFound))?;
    Ok(prepared(
        "platform_word",
        &id,
        w::T_WORD_REMOVE,
        lang,
        vec![
            w::WORD_REMOVE.fill(lang, &[("pattern", &pattern), ("id", &id)]),
            w::REASON.fill(lang, &[("reason", &required(input, "reason")?)]),
        ],
    ))
}

async fn word_remove_run(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<DeskView> {
    let id = required(input, "word")?;
    remove_core(
        db,
        staff,
        &id,
        DataReason {
            reason: required(input, "reason")?,
        },
    )
    .await?;
    Ok(DeskView::new(w::DONE.get(input.lang)).field(w::ID.get(input.lang), id))
}
boxed!(words_remove_card, word_remove_card, Prepared);
boxed!(words_remove, word_remove_run, DeskView);

async fn word_check_view(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<DeskView> {
    let lang = input.lang;
    let check = check_core(
        db,
        staff,
        DataWordCheck {
            text: required(input, "text")?,
        },
    )
    .await?;
    let said = match json(&check)["category"].as_str() {
        Some(category) => named(&WORD_CATEGORY, category, lang),
        None => w::NO_MATCH.get(lang).to_string(),
    };
    Ok(DeskView::new(w::T_WORD_CHECK.get(lang)).field(w::MATCH.get(lang), said))
}
boxed!(words_check, word_check_view, DeskView);

// ---- badges ----

/// The badge's name in `lang`, or its id
fn badge_name(id: &str, lang: Lang) -> String {
    let names = crate::util::official::badge_names(id);
    let code = match lang {
        Lang::Ar => "ar",
        Lang::De => "de",
        Lang::En => "en",
    };
    names
        .get(code)
        .or_else(|| names.get("en"))
        .cloned()
        .unwrap_or_else(|| id.to_string())
}

/// Beta's single badge gate, asked at card time as the confirmation will
/// ask it (Zrzur Desk's path, with the fresh code the card asks for):
/// refused here with a Denied record in the gate's own form; gives whether
/// the change needs the Owner (Privileged or Historical rule) and whether
/// it waits for a second staff member
async fn badge_gate(
    db: &Database,
    staff: &StaffContext,
    user: &str,
    badge: &str,
    give: bool,
) -> Result<(bool, bool)> {
    use revolt_database::{BadgeChange, BadgeDecision, BadgeMutation, BadgePath};
    let change = if give {
        BadgeChange::Grant
    } else {
        BadgeChange::Revoke
    };
    let mut actor = super::super::badges::actor_on(staff, BadgePath::Desk);
    // the confirmation needs a fresh code: the card checks the rest
    actor.step_up = true;
    let mutation = BadgeMutation {
        user_id: user.to_string(),
        badge: badge.to_string(),
        change,
        reason: String::new(),
        expires_at: None,
        source_ref: None,
    };
    match revolt_database::authorize_badge_mutation(db, &actor, &mutation).await? {
        Ok(authorized) => Ok((
            matches!(
                authorized.definition.rule,
                BadgeGrantRule::Privileged | BadgeGrantRule::Historical
            ),
            authorized.decision == BadgeDecision::NeedsSecondPerson,
        )),
        Err(denial) => {
            let word = if give { "grant" } else { "revoke" };
            let mut record = staff.record(
                &format!("staff.desk.badge.{word}"),
                Some(StaffPermission::BadgesManage),
            );
            record.target_kind = Some("user".to_string());
            record.target_id = Some(user.to_string());
            // the catalogue's id, never the typed text
            let known = revolt_database::badge_definition(badge)
                .map(|d| d.id)
                .unwrap_or("unknown");
            record.summary = Some(format!("{known} denied:{} via desk", denial.code()));
            record_platform_audit(db, record, AuditOutcome::Denied).await?;
            Err(denial.error())
        }
    }
}

async fn badge_card(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
    give: bool,
) -> Result<Prepared> {
    let lang = input.lang;
    let user = required_user(input, "user")?;
    let badge = required(input, "badge")?;
    // Zrzur Desk's own rule: not about yourself
    if user == staff.user.id {
        return Err(create_error!(NotPrivileged));
    }
    let (privileged, second_person) = badge_gate(db, staff, &user, &badge, give).await?;
    let who = person(db, &user).await;
    let (title, text) = if give {
        (w::T_BADGE_GIVE, w::BADGE_GIVE)
    } else {
        (w::T_BADGE_REMOVE, w::BADGE_REMOVE)
    };
    let mut lines = vec![text.fill(
        lang,
        &[("user", &who), ("badge", &badge_name(&badge, lang))],
    )];
    if give {
        if let Some(days) = input.integer("days") {
            let until = staff.now + days * 24 * 60 * 60 * 1000;
            lines.push(w::BADGE_UNTIL.fill(lang, &[("time", &super::registry::when(until))]));
        }
    }
    if second_person {
        lines.push(w::SECOND_PERSON.get(lang).to_string());
    }
    lines.push(w::REASON.fill(lang, &[("reason", &required(input, "reason")?)]));
    let mut prepared = prepared("user", &user, title, lang, lines);
    // a privileged badge, or taking any badge away: a fresh code
    prepared.irreversible = privileged || !give;
    // the end of a timed badge, as the card says it
    if let Some(days) = input.integer("days").filter(|_| give) {
        prepared.stored = vec![InteractionDataOption {
            name: "_expires_at".to_string(),
            kind: CommandOptionType::Integer,
            value: Some(InteractionOptionValue::Integer(
                staff.now + days * 24 * 60 * 60 * 1000,
            )),
            options: None,
        }];
    }
    Ok(prepared)
}

async fn give_card(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    badge_card(db, staff, input, true).await
}
async fn remove_badge_card(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<Prepared> {
    badge_card(db, staff, input, false).await
}

async fn give_run(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<DeskView> {
    let data = DataBadgeChange {
        badge: required(input, "badge")?,
        reason: required(input, "reason")?,
        expires_at: input.integer("_expires_at"),
    };
    let user = required_user(input, "user")?;
    let grant = on_heap(|| grant_core(db, staff, &user, data)).await?;
    Ok(done(json(&grant), BADGE_DONE, input.lang))
}
async fn remove_badge_run(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<DeskView> {
    let data = DataBadgeChange {
        badge: required(input, "badge")?,
        reason: required(input, "reason")?,
        expires_at: None,
    };
    let user = required_user(input, "user")?;
    let grant = on_heap(|| revoke_core(db, staff, &user, data)).await?;
    Ok(done(json(&grant), BADGE_DONE, input.lang))
}
boxed!(badge_give_card, give_card, Prepared);
boxed!(badge_give, give_run, DeskView);
boxed!(badge_remove_card, remove_badge_card, Prepared);
boxed!(badge_remove, remove_badge_run, DeskView);

// ---- the official mark ----

async fn propose_card(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    let lang = input.lang;
    let user = required_user(input, "user")?;
    let give = required(input, "action")? == "give";
    // the console core's own checks, before a card is made
    let subject = db.fetch_user(&user).await?;
    if subject.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    if user == staff.user.id {
        return Err(create_error!(CannotReportYourself));
    }
    if subject.official == give {
        return Err(create_error!(NoEffect));
    }
    if !give && is_seeded_official(&user) {
        return Err(create_error!(InvalidOperation));
    }
    let open = db.fetch_official_mark_requests().await?;
    if open
        .iter()
        .any(|r| r.user_id == user && status_of(r, staff.now) == "Pending")
    {
        return Err(create_error!(InvalidOperation));
    }
    let text = if give {
        w::PROPOSE_GIVE
    } else {
        w::PROPOSE_REMOVE
    };
    Ok(prepared(
        "user",
        &user,
        w::T_PROPOSE,
        lang,
        vec![
            text.fill(lang, &[("user", &person(db, &user).await)]),
            w::REASON.fill(lang, &[("reason", &required(input, "reason")?)]),
        ],
    ))
}

async fn propose_run(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<DeskView> {
    let data = DataOfficialProposal {
        grant: required(input, "action")? == "give",
        reason: required(input, "reason")?,
    };
    let user = required_user(input, "user")?;
    let view = on_heap(|| propose_core(db, staff, &user, data)).await?;
    Ok(done(json(&view), OFFICIAL_DONE, input.lang))
}
boxed!(official_propose_card, propose_card, Prepared);

async fn direct_card(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    let mut card = propose_card(db, staff, input).await?;
    card.title = w::T_OFFICIAL_DIRECT.get(input.lang).to_string();
    let last = card.lines.len().saturating_sub(1);
    card.lines.insert(last, w::OFFICIAL_DIRECT.get(input.lang).to_string());
    Ok(card)
}

async fn direct_run(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<DeskView> {
    let data = DataOfficialProposal {
        grant: required(input, "action")? == "give",
        reason: required(input, "reason")?,
    };
    let user = required_user(input, "user")?;
    let view = on_heap(|| direct_core(db, staff, &user, data)).await?;
    Ok(done(json(&view), OFFICIAL_DONE, input.lang))
}
boxed!(official_direct_card, direct_card, Prepared);
boxed!(official_direct, direct_run, DeskView);
boxed!(official_propose, propose_run, DeskView);

async fn confirm_card(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    let lang = input.lang;
    let id = required(input, "request")?;
    let request = db.fetch_official_mark_request(&id).await?;
    // the two-person rule: never your own proposal, never about you;
    // refused with the console's Denied record
    if request.requested_by == staff.user.id || request.user_id == staff.user.id {
        let mut record = staff.record(
            "staff.official.confirm",
            Some(StaffPermission::OfficialManage),
        );
        record.target_kind = Some("user".to_string());
        record.target_id = Some(request.user_id.clone());
        record.reason = Some(request.reason.clone());
        record.summary = Some(format!(
            "{} {} proposed by {}",
            if request.grant { "give" } else { "remove" },
            request.id,
            request.requested_by
        ));
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotPrivileged));
    }
    if status_of(&request, staff.now) != "Pending" {
        return Err(create_error!(InvalidOperation));
    }
    let text = if request.grant {
        w::CONFIRM_GIVE
    } else {
        w::CONFIRM_REMOVE
    };
    let line = text.fill(
        lang,
        &[
            ("id", &id),
            ("by", &person(db, &request.requested_by).await),
            ("user", &person(db, &request.user_id).await),
        ],
    );
    Ok(prepared(
        "user",
        &request.user_id,
        w::T_CONFIRM,
        lang,
        vec![line],
    ))
}

async fn confirm_run(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<DeskView> {
    let request = required(input, "request")?;
    let view = on_heap(|| confirm_core(db, staff, &request)).await?;
    Ok(done(json(&view), OFFICIAL_DONE, input.lang))
}
boxed!(official_confirm_card, confirm_card, Prepared);
boxed!(official_confirm, confirm_run, DeskView);

async fn refuse_card(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<Prepared> {
    let lang = input.lang;
    let id = required(input, "request")?;
    let request = db.fetch_official_mark_request(&id).await?;
    let user = person(db, &request.user_id).await;
    let line = if request.requested_by == staff.user.id {
        w::WITHDRAW.fill(lang, &[("id", &id), ("user", &user)])
    } else {
        w::REFUSE.fill(
            lang,
            &[
                ("id", &id),
                ("by", &person(db, &request.requested_by).await),
                ("user", &user),
            ],
        )
    };
    Ok(prepared(
        "user",
        &request.user_id,
        w::T_REFUSE,
        lang,
        vec![
            line,
            w::REASON.fill(lang, &[("reason", &required(input, "reason")?)]),
        ],
    ))
}

async fn refuse_run(db: &Database, staff: &StaffContext, input: &DeskInput) -> Result<DeskView> {
    let view = refuse_core(
        db,
        staff,
        &required(input, "request")?,
        DataOfficialRefusal {
            reason: required(input, "reason")?,
        },
    )
    .await?;
    Ok(done(json(&view), OFFICIAL_DONE, input.lang))
}
boxed!(official_refuse_card, refuse_card, Prepared);
boxed!(official_refuse, refuse_run, DeskView);

// ---- owner grants: a program badge from the two owners ----

/// The proposal as typed on the desk
fn owner_grant_data(input: &DeskInput) -> Result<DataOwnerGrantProposal> {
    Ok(DataOwnerGrantProposal {
        badge: required(input, "badge")?,
        reason: required(input, "reason")?,
        days: input.integer("days"),
    })
}

async fn grant_propose_card(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<Prepared> {
    let lang = input.lang;
    let user = required_user(input, "user")?;
    let data = owner_grant_data(input)?;
    // the core's own checks, before a card is made (the code comes next)
    let checked = on_heap(|| proposal_checks(db, staff, &user, &data, false)).await?;
    let mut lines = vec![w::GRANT_PROPOSE.fill(
        lang,
        &[
            ("user", &person(db, &checked.user_id).await),
            ("badge", &badge_name(checked.badge, lang)),
        ],
    )];
    if let Some(days) = data.days {
        lines.push(w::GRANT_DAYS.fill(lang, &[("days", &days.to_string())]));
    }
    lines.push(w::REASON.fill(lang, &[("reason", &data.reason)]));
    Ok(prepared(
        "user",
        &checked.user_id,
        w::T_GRANT_PROPOSE,
        lang,
        lines,
    ))
}

async fn grant_propose_run(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<DeskView> {
    let user = required_user(input, "user")?;
    let data = owner_grant_data(input)?;
    let view = on_heap(|| propose_owner_grant(db, staff, &user, data)).await?;
    Ok(done(json(&view), OWNER_GRANT_DONE, input.lang))
}
boxed!(badge_propose_grant_card, grant_propose_card, Prepared);

async fn grant_direct_card(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<Prepared> {
    let lang = input.lang;
    let user = required_user(input, "user")?;
    let data = owner_grant_data(input)?;
    let checked = on_heap(|| direct_checks(db, staff, &user, &data, false)).await?;
    let mut lines = vec![w::GRANT_DIRECT.fill(
        lang,
        &[
            ("user", &person(db, &checked.user_id).await),
            ("badge", &badge_name(checked.badge, lang)),
        ],
    )];
    if let Some(days) = data.days {
        lines.push(w::GRANT_DAYS.fill(lang, &[("days", &days.to_string())]));
    }
    lines.push(w::REASON.fill(lang, &[("reason", &data.reason)]));
    Ok(prepared(
        "user",
        &checked.user_id,
        w::T_GRANT_DIRECT,
        lang,
        lines,
    ))
}

async fn grant_direct_run(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<DeskView> {
    let user = required_user(input, "user")?;
    let data = owner_grant_data(input)?;
    let view = on_heap(|| give_directly(db, staff, &user, data)).await?;
    Ok(done(json(&view), OWNER_GRANT_DONE, input.lang))
}
boxed!(badge_give_direct_card, grant_direct_card, Prepared);
boxed!(badge_give_direct, grant_direct_run, DeskView);
boxed!(badge_propose_grant, grant_propose_run, DeskView);

async fn grant_confirm_card(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<Prepared> {
    let lang = input.lang;
    let id = required(input, "request")?;
    let checked = on_heap(|| confirmation_checks(db, staff, &id, false)).await?;
    let request = &checked.request;
    let line = w::GRANT_CONFIRM.fill(
        lang,
        &[
            ("id", &request.id),
            ("by", &person(db, &request.requested_by).await),
            ("user", &person(db, &request.user_id).await),
            ("badge", &badge_name(&request.badge, lang)),
        ],
    );
    let mut lines = vec![line];
    if let Some(days) = request.days {
        lines.push(w::GRANT_DAYS.fill(lang, &[("days", &days.to_string())]));
    }
    lines.push(w::REASON.fill(lang, &[("reason", &request.reason)]));
    Ok(prepared(
        "user",
        &request.user_id,
        w::T_GRANT_CONFIRM,
        lang,
        lines,
    ))
}

async fn grant_confirm_run(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<DeskView> {
    let request = required(input, "request")?;
    let view = on_heap(|| confirm_owner_grant(db, staff, &request)).await?;
    Ok(done(json(&view), OWNER_GRANT_DONE, input.lang))
}
boxed!(badge_confirm_grant_card, grant_confirm_card, Prepared);
boxed!(badge_confirm_grant, grant_confirm_run, DeskView);

async fn grant_refuse_card(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<Prepared> {
    let lang = input.lang;
    let id = required(input, "request")?;
    let reason = required(input, "reason")?;
    let (request, _) = on_heap(|| refusal_checks(db, staff, &id, false)).await?;
    let user = person(db, &request.user_id).await;
    let badge = badge_name(&request.badge, lang);
    let line = if request.requested_by == staff.user.id {
        w::GRANT_WITHDRAW.fill(
            lang,
            &[("id", &request.id), ("badge", &badge), ("user", &user)],
        )
    } else {
        w::GRANT_REFUSE.fill(
            lang,
            &[
                ("id", &request.id),
                ("by", &person(db, &request.requested_by).await),
                ("badge", &badge),
                ("user", &user),
            ],
        )
    };
    Ok(prepared(
        "user",
        &request.user_id,
        w::T_GRANT_REFUSE,
        lang,
        vec![line, w::REASON.fill(lang, &[("reason", &reason)])],
    ))
}

async fn grant_refuse_run(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<DeskView> {
    let request = required(input, "request")?;
    let data = DataOwnerGrantRefusal {
        reason: required(input, "reason")?,
    };
    let view = on_heap(|| refuse_owner_grant(db, staff, &request, data)).await?;
    Ok(done(json(&view), OWNER_GRANT_DONE, input.lang))
}
boxed!(badge_refuse_grant_card, grant_refuse_card, Prepared);
boxed!(badge_refuse_grant, grant_refuse_run, DeskView);

/// Most proposals one answer lists
const GRANTS_SHOWN: usize = 20;

async fn grants_pending_view(
    db: &Database,
    staff: &StaffContext,
    input: &DeskInput,
) -> Result<DeskView> {
    let lang = input.lang;
    let pending = on_heap(|| pending_owner_grants(db, staff)).await?;
    let mut view = DeskView::new(w::T_GRANTS_PENDING.get(lang))
        .field(w::WAITING.get(lang), pending.len().to_string());
    for request in pending.iter().take(GRANTS_SHOWN) {
        let user = request
            .username
            .clone()
            .unwrap_or_else(|| request.user_id.clone());
        let by = request
            .requested_by_name
            .clone()
            .unwrap_or_else(|| request.requested_by.clone());
        view = view.line(w::GRANT_ROW.fill(
            lang,
            &[
                ("id", &request.id),
                ("badge", &badge_name(&request.badge, lang)),
                ("user", &user),
                ("by", &by),
                ("time", &super::registry::when(request.expires_at)),
            ],
        ));
    }
    Ok(view)
}
boxed!(badge_grants_pending, grants_pending_view, DeskView);

// ---- the registry entries ----

const fn opt(
    name: &'static str,
    kind: CommandOptionType,
    required: bool,
    description: Text,
) -> DeskOption {
    DeskOption {
        name,
        kind,
        required,
        description,
        choices: &[],
        max_length: None,
        min_value: None,
        max_value: None,
    }
}

const fn text(name: &'static str, required: bool, max: u32, description: Text) -> DeskOption {
    DeskOption {
        max_length: Some(max),
        ..opt(name, CommandOptionType::String, required, description)
    }
}

const fn choice(
    value: &'static str,
    en: &'static str,
    ar: &'static str,
    de: &'static str,
) -> DeskChoice {
    DeskChoice {
        value,
        name: t(en, ar, de),
    }
}

const fn id(name: &'static str) -> DeskOption {
    text(name, true, 64, t("ID", "المعرّف", "ID"))
}

const USER: DeskOption = opt(
    "user",
    CommandOptionType::User,
    true,
    t(
        "User ID or name#tag",
        "معرّف المستخدم أو الاسم#الرمز",
        "Benutzer-ID oder Name#Tag",
    ),
);
const REASON: DeskOption = text("reason", true, 300, t("Reason", "السبب", "Grund"));
const REASON_OPTIONAL: DeskOption = text(
    "reason",
    false,
    300,
    t(
        "Reason (needed to refuse)",
        "السبب (لازم للرفض)",
        "Grund (zum Ablehnen nötig)",
    ),
);

/// How long an owner-granted badge lasts, as `badge give` allows
const OWNER_GRANT_DAYS: DeskOption = DeskOption {
    min_value: Some(1.0),
    max_value: Some(3650.0),
    ..opt(
        "days",
        CommandOptionType::Integer,
        false,
        t("For days", "لمدة أيام", "Für Tage"),
    )
};

const KIND: DeskOption = DeskOption {
    choices: &[
        choice("server", "Server", "سيرفر", "Server"),
        choice("bot", "Bot", "بوت", "Bot"),
    ],
    ..opt(
        "kind",
        CommandOptionType::String,
        true,
        t("What is listed", "ما المُدرج", "Was gelistet ist"),
    )
};
const WAITING_KIND: DeskOption = DeskOption {
    choices: &[
        choice("server", "Servers", "السيرفرات", "Server"),
        choice("bot", "Bots", "البوتات", "Bots"),
        choice("both", "Both", "كلاهما", "Beides"),
    ],
    ..opt(
        "kind",
        CommandOptionType::String,
        false,
        t("Which requests", "أي الطلبات", "Welche Anfragen"),
    )
};
const DECISION: DeskOption = DeskOption {
    choices: &[
        choice("Approve", "Approve", "قبول", "Annehmen"),
        choice("Deny", "Deny", "رفض", "Ablehnen"),
        choice(
            "Remove",
            "Remove from Discover",
            "إزالة من الاستكشاف",
            "Aus Discover entfernen",
        ),
        choice("Review", "Under review", "قيد المراجعة", "In Prüfung"),
    ],
    ..opt(
        "decision",
        CommandOptionType::String,
        true,
        t("Decision", "القرار", "Entscheidung"),
    )
};
const VERIFY_DECISION: DeskOption = DeskOption {
    choices: &[
        choice("approve", "Approve", "قبول", "Annehmen"),
        choice("deny", "Deny", "رفض", "Ablehnen"),
        choice("changes", "Ask for changes", "طلب تعديلات", "Änderungen anfordern"),
    ],
    ..opt(
        "decision",
        CommandOptionType::String,
        true,
        t("Decision", "القرار", "Entscheidung"),
    )
};
const DESIGN_ACTION: DeskOption = DeskOption {
    choices: &[
        choice("approve", "Approve", "قبول", "Annehmen"),
        choice("reject", "Reject", "رفض", "Ablehnen"),
        choice("suspend", "Take down", "إزالة", "Sperren"),
    ],
    ..opt(
        "action",
        CommandOptionType::String,
        true,
        t("Decision", "القرار", "Entscheidung"),
    )
};
const PLUGIN_ACTION: DeskOption = DeskOption {
    choices: &[
        choice(
            "approve",
            "Approve release",
            "قبول النسخة",
            "Version freigeben",
        ),
        choice("reject", "Reject release", "رفض النسخة", "Version ablehnen"),
        choice(
            "revoke",
            "Revoke release",
            "سحب النسخة",
            "Version zurückziehen",
        ),
        choice(
            "suspend",
            "Suspend plugin",
            "إيقاف الإضافة",
            "Plugin sperren",
        ),
        choice(
            "reinstate",
            "Reinstate plugin",
            "إعادة الإضافة",
            "Plugin wiederherstellen",
        ),
        choice("remove", "Remove plugin", "حذف الإضافة", "Plugin entfernen"),
        choice(
            "verify",
            "Verify publisher",
            "توثيق الناشر",
            "Herausgeber verifizieren",
        ),
        choice(
            "suspend_publisher",
            "Suspend publisher",
            "إيقاف الناشر",
            "Herausgeber sperren",
        ),
        choice(
            "reinstate_publisher",
            "Reinstate publisher",
            "إعادة الناشر",
            "Herausgeber wiederherstellen",
        ),
    ],
    ..opt(
        "action",
        CommandOptionType::String,
        true,
        t("Decision", "القرار", "Entscheidung"),
    )
};
const CREATOR_ACTION: DeskOption = DeskOption {
    choices: &[
        choice(
            "grant",
            "Make a creator",
            "منح صفة المبدع",
            "Zum Creator machen",
        ),
        choice("suspend", "Suspend", "إيقاف", "Sperren"),
        choice("revoke", "Revoke", "سحب", "Entziehen"),
        choice("reinstate", "Reinstate", "إعادة", "Wiederherstellen"),
    ],
    ..opt(
        "action",
        CommandOptionType::String,
        true,
        t("Change", "التغيير", "Änderung"),
    )
};
const WORD_CATEGORY: DeskOption = DeskOption {
    choices: &[
        choice("Harassment", "Harassment", "تحرش", "Belästigung"),
        choice(
            "HateOrThreats",
            "Hate or threats",
            "كراهية أو تهديد",
            "Hass oder Drohungen",
        ),
        choice(
            "SexualContent",
            "Sexual content",
            "محتوى جنسي",
            "Sexuelle Inhalte",
        ),
        choice("Spam", "Spam", "رسائل مزعجة", "Spam"),
        choice("Other", "Other", "أخرى", "Sonstiges"),
    ],
    ..opt(
        "category",
        CommandOptionType::String,
        true,
        t("Category", "الفئة", "Kategorie"),
    )
};
const OFFICIAL_ACTION: DeskOption = DeskOption {
    choices: &[
        choice("give", "Give the mark", "منح العلامة", "Markierung geben"),
        choice(
            "remove",
            "Remove the mark",
            "سحب العلامة",
            "Markierung entziehen",
        ),
    ],
    ..opt(
        "action",
        CommandOptionType::String,
        true,
        t("Change", "التغيير", "Änderung"),
    )
};

const fn entry(
    group: &'static str,
    name: &'static str,
    description: Text,
    options: &'static [DeskOption],
    permission: StaffPermission,
    irreversible: bool,
    prepare: Option<Prepare>,
    handler: super::registry::Handler,
) -> DeskCommand {
    DeskCommand {
        area: Some("review"),
        group: Some(group),
        name,
        description,
        options,
        permission: Some(permission),
        changes: prepare.is_some(),
        irreversible,
        plugins: false,
        prepare,
        handler,
        verify: None,
    }
}

use StaffPermission as P;

pub static GROUPS: &[DeskGroup] = &[
    DeskGroup {
        name: "discover",
        description: t("Discover", "الاستكشاف", "Discover"),
    },
    DeskGroup {
        name: "verification",
        description: t("Bot verification", "توثيق البوتات", "Bot-Verifizierung"),
    },
    DeskGroup {
        name: "design",
        description: t("Designs", "التصاميم", "Designs"),
    },
    DeskGroup {
        name: "plugin",
        description: t("Plugins", "الإضافات", "Plugins"),
    },
    DeskGroup {
        name: "creator",
        description: t("Creators", "المبدعون", "Creator"),
    },
    DeskGroup {
        name: "badge",
        description: t("Badges", "الشارات", "Abzeichen"),
    },
    DeskGroup {
        name: "official",
        description: t("Official mark", "العلامة الرسمية", "Offizielle Markierung"),
    },
];

pub static ENTRIES: &[DeskCommand] = &[
    entry(
        "discover",
        "decide",
        t("Decide a request", "البت في طلب", "Anfrage entscheiden"),
        &[
            KIND,
            id("id"),
            DECISION,
            opt(
                "featured",
                CommandOptionType::Boolean,
                false,
                t("Featured", "مميّز", "Hervorgehoben"),
            ),
            text(
                "reason",
                false,
                300,
                t(
                    "Reason (deny, remove)",
                    "السبب (رفض، إزالة)",
                    "Grund (ablehnen, entfernen)",
                ),
            ),
        ],
        P::ReviewsDiscover,
        false,
        Some(discover_decide_card),
        discover_decide,
    )
    .checked(discover_decide_verify),
    // each one as the single approval above, at most 50 per confirmation
    entry(
        "discover",
        "approve_waiting",
        t(
            "Approve every waiting request",
            "قبول كل الطلبات المنتظرة",
            "Alle wartenden annehmen",
        ),
        &[
            WAITING_KIND,
            text(
                "note",
                false,
                300,
                t(
                    "Note for the owners",
                    "ملاحظة للمالكين",
                    "Notiz an die Besitzer",
                ),
            ),
        ],
        P::ReviewsDiscover,
        false,
        Some(approve_waiting_card),
        approve_waiting,
    ),
    entry(
        "verification",
        "decide",
        t(
            "Decide a verification",
            "البت في توثيق",
            "Verifizierung entscheiden",
        ),
        &[
            id("request"),
            VERIFY_DECISION,
            text(
                "note",
                false,
                300,
                t(
                    "Note for the owner (needed to deny or ask for changes)",
                    "ملاحظة للمالك (لازمة للرفض أو طلب التعديلات)",
                    "Notiz an die Besitzer (zum Ablehnen oder für Änderungen nötig)",
                ),
            ),
        ],
        P::ReviewsBots,
        false,
        Some(verification_decide_card),
        verification_decide,
    ),
    entry(
        "bot",
        "unverify",
        t(
            "Take a bot's mark away",
            "سحب توثيق بوت",
            "Verifizierung entfernen",
        ),
        &[id("bot"), REASON],
        P::ServersRestrict,
        true,
        Some(bot_unverify_card),
        bot_unverify,
    ),
    // also the review room's form (`zd:act:bot-edit:<bot id>`)
    entry(
        "bot",
        "edit",
        t("Edit a bot's profile", "تعديل ملف بوت", "Bot-Profil bearbeiten"),
        &[
            id("bot"),
            text("name", false, 32, t("Name", "الاسم", "Name")),
            text(
                "description",
                false,
                DESCRIPTION_MAX as u32,
                t("Description (- removes it)", "الوصف (- يحذفه)", "Beschreibung (- entfernt sie)"),
            ),
            text(
                "links",
                false,
                1000,
                t("Links (- removes them)", "الروابط (- يحذفها)", "Links (- entfernt sie)"),
            ),
            text(
                "privacy",
                false,
                300,
                t(
                    "Privacy policy link (- removes it)",
                    "رابط سياسة الخصوصية (- يحذفه)",
                    "Link zur Datenschutzerklärung (- entfernt ihn)",
                ),
            ),
            text(
                "terms",
                false,
                300,
                t(
                    "Terms of service link (- removes it)",
                    "رابط شروط الخدمة (- يحذفه)",
                    "Link zu den Nutzungsbedingungen (- entfernt ihn)",
                ),
            ),
        ],
        P::ReviewsBots,
        false,
        Some(bot_edit_card),
        bot_edit_save,
    ),
    // the console asks for a step-up on every design decision
    entry(
        "design",
        "review",
        t("Decide a design", "البت في تصميم", "Design entscheiden"),
        &[id("design"), DESIGN_ACTION, REASON_OPTIONAL],
        P::ReviewsDesigns,
        true,
        Some(design_review_card),
        design_review,
    ),
    // the console asks for a step-up on every plugin decision; only while
    // plugins are on
    DeskCommand {
        plugins: true,
        ..entry(
            "plugin",
            "review",
            t("Decide a plugin", "البت في إضافة", "Plugin entscheiden"),
            &[
                id("id"),
                PLUGIN_ACTION,
                REASON_OPTIONAL,
                opt(
                    "verify_publisher",
                    CommandOptionType::Boolean,
                    false,
                    t(
                        "Verify the publisher too",
                        "توثيق الناشر أيضًا",
                        "Herausgeber auch verifizieren",
                    ),
                ),
                opt(
                    "acknowledge_high_risk",
                    CommandOptionType::Boolean,
                    false,
                    t(
                        "High risk understood",
                        "الخطورة العالية مفهومة",
                        "Hohes Risiko verstanden",
                    ),
                ),
            ],
            P::ReportsResolve,
            true,
            Some(plugin_review_card),
            plugin_review,
        )
    },
    entry(
        "creator",
        "change",
        t("Change a creator", "تغيير حالة مبدع", "Creator ändern"),
        &[USER, CREATOR_ACTION, REASON],
        P::CreatorsManage,
        false,
        Some(creator_change_card),
        creator_change,
    )
    .checked(about_yourself_verify),
    entry(
        "words",
        "add",
        t("Add a word", "إضافة كلمة", "Wort hinzufügen"),
        &[
            text(
                "pattern",
                true,
                100,
                t("Word or pattern", "الكلمة أو النمط", "Wort oder Muster"),
            ),
            WORD_CATEGORY,
            REASON,
            opt(
                "allow",
                CommandOptionType::Boolean,
                false,
                t("Allow it", "السماح بها", "Erlauben"),
            ),
            text("note", false, 300, t("Note", "ملاحظة", "Notiz")),
        ],
        P::ReportsResolve,
        false,
        Some(words_add_card),
        words_add,
    ),
    entry(
        "words",
        "remove",
        t("Remove a word", "حذف كلمة", "Wort entfernen"),
        &[id("word"), REASON],
        P::ReportsResolve,
        true,
        Some(words_remove_card),
        words_remove,
    ),
    entry(
        "words",
        "check",
        t("Check a text", "فحص نص", "Text prüfen"),
        &[text("text", true, 2000, t("Text", "النص", "Text"))],
        P::ReportsRead,
        false,
        None,
        words_check,
    ),
    entry(
        "badge",
        "give",
        t("Give a badge", "منح شارة", "Abzeichen vergeben"),
        &[
            USER,
            id("badge"),
            REASON,
            DeskOption {
                min_value: Some(1.0),
                max_value: Some(3650.0),
                ..opt(
                    "days",
                    CommandOptionType::Integer,
                    false,
                    t("For days", "لمدة أيام", "Für Tage"),
                )
            },
        ],
        P::BadgesManage,
        false,
        Some(badge_give_card),
        badge_give,
    )
    .checked(about_yourself_verify),
    entry(
        "badge",
        "remove",
        t("Take a badge away", "سحب شارة", "Abzeichen entziehen"),
        &[USER, id("badge"), REASON],
        P::BadgesManage,
        true,
        Some(badge_remove_card),
        badge_remove,
    )
    .checked(about_yourself_verify),
    // the owners give a program badge without its record: one proposes,
    // the other confirms; both Owners, both with a fresh code
    entry(
        "badge",
        "propose_grant",
        t(
            "Propose giving a program badge (Owner)",
            "اقتراح منح شارة برنامج (المالك)",
            "Programmabzeichen vorschlagen (Owner)",
        ),
        &[USER, id("badge"), REASON, OWNER_GRANT_DAYS],
        P::BadgesManage,
        true,
        Some(badge_propose_grant_card),
        badge_propose_grant,
    )
    .checked(about_yourself_verify),
    // the leadership gives one at once (owner, 2026-11-30)
    entry(
        "badge",
        "give_direct",
        t(
            "Give a program badge now (Leadership)",
            "منح شارة برنامج الآن (القيادة)",
            "Programmabzeichen jetzt geben (Leitung)",
        ),
        &[USER, id("badge"), REASON, OWNER_GRANT_DAYS],
        P::BadgesManage,
        true,
        Some(badge_give_direct_card),
        badge_give_direct,
    )
    .checked(about_yourself_verify),
    entry(
        "badge",
        "confirm_grant",
        t(
            "Confirm an owner grant (Owner)",
            "تأكيد منح المالك (المالك)",
            "Owner-Vergabe bestätigen (Owner)",
        ),
        &[id("request")],
        P::BadgesManage,
        true,
        Some(badge_confirm_grant_card),
        badge_confirm_grant,
    ),
    entry(
        "badge",
        "refuse_grant",
        t(
            "Refuse an owner grant (Owner)",
            "رفض منح المالك (المالك)",
            "Owner-Vergabe ablehnen (Owner)",
        ),
        &[id("request"), REASON],
        P::BadgesManage,
        true,
        Some(badge_refuse_grant_card),
        badge_refuse_grant,
    ),
    entry(
        "badge",
        "grants_pending",
        t(
            "Owner grants waiting (Owner)",
            "منح المالك المنتظرة (المالك)",
            "Wartende Owner-Vergaben (Owner)",
        ),
        &[],
        P::BadgesManage,
        false,
        None,
        badge_grants_pending,
    ),
    // the console asks for a step-up on every change of the official mark
    entry(
        "official",
        "propose",
        t(
            "Propose the mark",
            "اقتراح العلامة",
            "Markierung vorschlagen",
        ),
        &[USER, OFFICIAL_ACTION, REASON],
        P::OfficialManage,
        true,
        Some(official_propose_card),
        official_propose,
    ),
    // the owner and Leadership: at once, no second person (owner, 2026-11-30)
    entry(
        "official",
        "direct",
        t(
            "Give or remove the mark now (Leadership)",
            "منح العلامة أو سحبها الآن (القيادة)",
            "Markierung jetzt geben oder nehmen (Leitung)",
        ),
        &[USER, OFFICIAL_ACTION, REASON],
        P::OfficialManage,
        true,
        Some(official_direct_card),
        official_direct,
    ),
    entry(
        "official",
        "confirm",
        t("Confirm a proposal", "تأكيد اقتراح", "Vorschlag bestätigen"),
        &[id("request")],
        P::OfficialManage,
        true,
        Some(official_confirm_card),
        official_confirm,
    ),
    entry(
        "official",
        "refuse",
        t("Refuse a proposal", "رفض اقتراح", "Vorschlag ablehnen"),
        &[id("request"), REASON],
        P::OfficialManage,
        true,
        Some(official_refuse_card),
        official_refuse,
    ),
];
