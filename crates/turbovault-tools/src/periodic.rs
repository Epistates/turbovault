//! Daily, weekly, monthly, quarterly and yearly notes, named and placed the
//! way the vault's own settings say.
//!
//! The settings come from the Periodic Notes community plugin
//! (`.obsidian/plugins/periodic-notes/data.json`) when it's enabled and the
//! period is turned on there, and otherwise, for daily notes, from the core
//! Daily notes plugin (`.obsidian/daily-notes.json`). Each holds a `folder`,
//! a moment.js `format` for the note's name (which may include `/` to file
//! notes into subfolders) and a `template` path. A period with no settings
//! uses the plugins' defaults: `YYYY-MM-DD`, `gggg-[W]ww`, `YYYY-MM`,
//! `YYYY-[Q]Q` and `YYYY`, in the vault root, with no template.
//!
//! These files live under `.obsidian`, which no note tool reaches. They are
//! read here directly, for their settings only, and never written.
//!
//! A new note's template is filled the way Obsidian fills it. Under the
//! core Daily notes plugin that is `{{title}}`, `{{date}}` and `{{time}}`
//! (in the Templates plugin's date and time formats, `YYYY-MM-DD` and
//! `HH:mm` unless `.obsidian/templates.json` says otherwise),
//! `{{date:FORMAT}}` and `{{time:FORMAT}}`, `{{yesterday}}` and
//! `{{tomorrow}}`. Under the Periodic Notes plugin it is what that plugin's
//! obsidian-daily-notes-interface does: a bare `{{date}}` is the note's own
//! name format (a monthly note's `{{date}}` is `2026-10`), `{{date+1d:FORMAT}}`
//! and `{{time-2h}}` take an offset in `y`, `Q`, `M`, `w`, `d`, `h`, `m` or
//! `s`, a format is trimmed, and a weekly note fills `{{sunday:FORMAT}}`
//! through `{{saturday:FORMAT}}` with that day of the note's own week.
//!
//! Locale weeks (`gggg-[W]ww`, the default weekly name) follow moment's
//! locale, which Obsidian sets from the app's language. That language is
//! kept by the app, not in the vault, so the only vault setting that says
//! anything about it is the Calendar plugin's (`.obsidian/plugins/calendar/data.json`,
//! when the plugin is enabled): its `localeOverride` names a locale and its
//! `weekStart` a first day of the week, which it applies to moment the same
//! way. Without one, weeks follow moment's `en` rules (Sunday start, week 1
//! holds January 1). An ISO format (`GGGG-[W]WW`) always uses ISO weeks.

use std::path::Path;
use std::sync::Arc;

use chrono::{Datelike, Days, NaiveDate, NaiveDateTime, NaiveTime};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use turbovault_core::Precondition;
use turbovault_core::prelude::*;
use turbovault_vault::VaultManager;

use crate::moment_format::{WeekRules, format_in, start_of_locale_week_in, uses_iso_weeks};

/// A kind of periodic note: `Daily`, `Weekly`, `Monthly`, `Quarterly` or
/// `Yearly`.
// The variants are described here: a doc comment on each would turn the
// enum's JSON Schema from a plain `enum` into a longer `oneOf`.
#[allow(missing_docs)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Period {
    Daily,
    Weekly,
    Monthly,
    Quarterly,
    Yearly,
}

impl Period {
    fn key(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
            Self::Quarterly => "quarterly",
            Self::Yearly => "yearly",
        }
    }

    fn default_format(self) -> &'static str {
        match self {
            Self::Daily => "YYYY-MM-DD",
            Self::Weekly => "gggg-[W]ww",
            Self::Monthly => "YYYY-MM",
            Self::Quarterly => "YYYY-[Q]Q",
            Self::Yearly => "YYYY",
        }
    }
}

/// Where a period's notes go and how they're named, and which settings
/// said so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct PeriodSettings {
    /// Vault-relative folder the notes go in; empty for the vault root.
    pub folder: String,
    /// The moment.js format that names a note from its date, such as
    /// `YYYY-MM-DD`.
    pub format: String,
    /// The template note, vault-relative with its extension, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// `periodic-notes`, `daily-notes` or `default`.
    pub source: &'static str,
}

/// A periodic note, found or created.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct PeriodicNote {
    /// Which kind of periodic note it is.
    pub period: Period,
    /// The first day of the period, `YYYY-MM-DD`.
    pub date: String,
    /// Where the note is, or would be, vault-relative.
    pub path: String,
    /// Whether the note exists now.
    pub exists: bool,
    /// Whether this call created it.
    pub created: bool,
    /// The settings that placed and named it.
    pub settings: PeriodSettings,
    /// The note's markdown, when it exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Its hash, for a later write's `expected_hash`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

/// The settings for `period` in the vault at `root`.
///
/// This reads files, so it blocks; [`load_settings`] is the same for async
/// code.
pub fn settings(root: &Path, period: Period) -> Result<PeriodSettings> {
    let plugin_enabled = read_json(root, ".obsidian/community-plugins.json")?
        .and_then(|value| value.as_array().cloned())
        .is_some_and(|plugins| plugins.iter().any(|p| p == "periodic-notes"));
    if plugin_enabled
        && let Some(data) = read_json(root, ".obsidian/plugins/periodic-notes/data.json")?
        && let Some(entry) = data.get(period.key())
        && entry
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        return Ok(from_entry(entry, period, "periodic-notes"));
    }
    if period == Period::Daily
        && let Some(entry) = read_json(root, ".obsidian/daily-notes.json")?
    {
        return Ok(from_entry(&entry, period, "daily-notes"));
    }
    Ok(PeriodSettings {
        folder: String::new(),
        format: period.default_format().to_string(),
        template: None,
        source: "default",
    })
}

/// [`settings`], read on the blocking pool so a slow disk doesn't hold up
/// an async worker.
pub async fn load_settings(root: &Path, period: Period) -> Result<PeriodSettings> {
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || settings(&root, period))
        .await
        .map_err(|error| Error::Other(format!("settings read task failed: {error}")))?
}

fn from_entry(entry: &Value, period: Period, source: &'static str) -> PeriodSettings {
    let text = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    PeriodSettings {
        folder: text("folder")
            .map(|folder| folder.trim_matches('/').to_string())
            .unwrap_or_default(),
        format: text("format").unwrap_or_else(|| period.default_format().to_string()),
        template: text("template").map(|template| {
            let template = template.trim_start_matches('/');
            if Path::new(template).extension().is_some() {
                template.to_string()
            } else {
                format!("{template}.md")
            }
        }),
        source,
    }
}

/// A JSON settings file at `relative` under the vault at `root`, or `None`
/// when there is none. One that exists but isn't JSON is an error: guessing
/// at defaults would put notes in the wrong place.
///
/// The vault may come from anyone, so only a regular file really inside it
/// is read: a symlink on the way to it, or at it, is refused rather than
/// followed, and so is a pipe or device. No more than the size limit (and
/// one byte to tell) is ever read, whatever size the file reports.
///
/// This blocks.
pub(crate) fn read_json(root: &Path, relative: &str) -> Result<Option<Value>> {
    const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;
    let shown = relative;
    let refused = |why: &str| {
        Error::config_error(format!(
            "cannot read {shown}: {why}. Obsidian's settings are read only from regular \
             files inside the vault's own .obsidian folder"
        ))
    };
    let mut path = root.to_path_buf();
    for part in Path::new(relative).components() {
        path.push(part);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(refused("it is or is inside a symbolic link"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(Error::config_error(format!("cannot read {shown}: {error}")));
            }
        }
    }
    let bytes = match turbovault_core::safe_fs::read_regular_file(&path, MAX_SETTINGS_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::FileTooLarge => {
            return Err(Error::config_error(format!(
                "{shown} is larger than a settings file should be"
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => {
            return Err(refused("it is not a regular file"));
        }
        Err(error) => return Err(Error::config_error(format!("cannot read {shown}: {error}"))),
    };
    let text = String::from_utf8(bytes)
        .map_err(|_| Error::config_error(format!("{shown} is not valid UTF-8")))?;
    if text.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|error| Error::config_error(format!("{shown} is not valid JSON: {error}")))
}

/// The week rules the vault's settings give moment: the Calendar plugin's
/// locale override and week start, when it's enabled and sets them, and
/// otherwise moment's `en` rules. A locale this doesn't know the rules of
/// keeps the `en` ones.
pub fn week_rules(root: &Path) -> Result<WeekRules> {
    let enabled = read_json(root, ".obsidian/community-plugins.json")?
        .and_then(|value| value.as_array().cloned())
        .is_some_and(|plugins| plugins.iter().any(|p| p == "calendar"));
    if !enabled {
        return Ok(WeekRules::US);
    }
    let Some(data) = read_json(root, ".obsidian/plugins/calendar/data.json")? else {
        return Ok(WeekRules::US);
    };
    let text = |key: &str| data.get(key).and_then(Value::as_str).map(str::trim);
    let mut rules = text("localeOverride")
        .filter(|locale| !locale.is_empty() && *locale != "system-default")
        .and_then(WeekRules::for_locale)
        .unwrap_or(WeekRules::US);
    if let Some(day) = text("weekStart").and_then(|day| weekday_offset(&day.to_lowercase())) {
        rules = rules.starting_on(day as u32);
    }
    Ok(rules)
}

/// The first day of the `period` holding `date`. A week starts on Sunday,
/// as in Obsidian's default locale, unless the name format numbers weeks
/// the ISO way, whose weeks start on Monday.
pub fn period_start(period: Period, date: NaiveDate, format: &str) -> NaiveDate {
    period_start_in(period, date, format, WeekRules::US)
}

/// The first day of the `period` holding `date`, with locale weeks starting
/// the way `week` says. A name format that numbers weeks the ISO way starts
/// them on Monday whatever the locale.
pub fn period_start_in(
    period: Period,
    date: NaiveDate,
    format: &str,
    week: WeekRules,
) -> NaiveDate {
    match period {
        Period::Daily => date,
        Period::Weekly if uses_iso_weeks(format) => {
            date - Days::new(u64::from(date.weekday().num_days_from_monday()))
        }
        Period::Weekly => start_of_locale_week_in(date, week),
        Period::Monthly => date.with_day(1).unwrap_or(date),
        Period::Quarterly => {
            NaiveDate::from_ymd_opt(date.year(), date.month0() / 3 * 3 + 1, 1).unwrap_or(date)
        }
        Period::Yearly => NaiveDate::from_ymd_opt(date.year(), 1, 1).unwrap_or(date),
    }
}

/// The vault-relative path of the `period` note for `start`.
pub fn note_path(settings: &PeriodSettings, start: NaiveDate) -> Result<String> {
    note_path_in(settings, start, WeekRules::US)
}

/// The vault-relative path of the `period` note for `start`, numbering
/// locale weeks the way `week` says.
pub fn note_path_in(
    settings: &PeriodSettings,
    start: NaiveDate,
    week: WeekRules,
) -> Result<String> {
    let name = format_in(start.and_time(NaiveTime::MIN), &settings.format, week)
        .map_err(Error::validation_error)?;
    let name = name.trim_matches('/');
    if name.is_empty() {
        return Err(Error::validation_error(format!(
            "the note name format {:?} produces an empty name",
            settings.format
        )));
    }
    Ok(if settings.folder.is_empty() {
        format!("{name}.md")
    } else {
        format!("{}/{name}.md", settings.folder)
    })
}

/// The `period` note holding `date`: read if it exists, and created from
/// its template when `create` is set and it doesn't.
pub async fn get_periodic_note(
    manager: &Arc<VaultManager>,
    period: Period,
    date: NaiveDate,
    now: NaiveDateTime,
    create: bool,
    message: &str,
) -> Result<PeriodicNote> {
    let root = manager.vault_path().clone();
<<<<<<< HEAD
    let settings = settings(&root, period)?;
    let week = week_rules(&root)?;
    let start = period_start_in(period, date, &settings.format, week);
    let path = note_path_in(&settings, start, week)?;
=======
    let settings = load_settings(&root, period).await?;
    let start = period_start(period, date, &settings.format);
    let path = note_path(&settings, start)?;
>>>>>>> f08cdab (fix(tools): read periodic-note settings only from regular files in the vault)

    let existing = match manager.read_file(Path::new(&path)).await {
        Ok(content) => Some(content),
        Err(Error::FileNotFound { .. }) => None,
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let mut note = PeriodicNote {
        period,
        date: start.format("%Y-%m-%d").to_string(),
        path: path.clone(),
        exists: existing.is_some(),
        created: false,
        settings,
        content: None,
        hash: None,
    };
    let content = match existing {
        Some(content) => content,
        None if create => {
            let content = match &note.settings.template {
                Some(template) => {
                    let template_text = manager.read_file(Path::new(template)).await.map_err(
                        |error| match error {
                            Error::FileNotFound { .. } => Error::not_found(format!(
                                "template {template} (set for {} notes in Obsidian's settings)",
                                period.key()
                            )),
                            other => other,
                        },
                    )?;
<<<<<<< HEAD
                    let filling = Filling {
=======
                    let time_settings = {
                        let root = root.clone();
                        tokio::task::spawn_blocking(move || template_formats(&root))
                            .await
                            .map_err(|error| {
                                Error::Other(format!("settings read task failed: {error}"))
                            })??
                    };
                    fill_template(
                        &template_text,
>>>>>>> f08cdab (fix(tools): read periodic-note settings only from regular files in the vault)
                        period,
                        start,
                        now,
                        path: &note.path,
                        note_format: &note.settings.format,
                        formats: template_formats(&root)?,
                        periodic_notes: note.settings.source == "periodic-notes",
                        week,
                    };
                    fill_template(&template_text, &filling)?
                }
                None => String::new(),
            };
            manager
                .write_file(
                    Path::new(&path),
                    &content,
                    Precondition::ExpectAbsent,
                    message,
                )
                .await?;
            note.exists = true;
            note.created = true;
            content
        }
        None => return Ok(note),
    };
    note.hash = Some(manager.hash_bytes(content.as_bytes())?);
    note.content = Some(content);
    Ok(note)
}

/// The Templates plugin's `{{date}}` and `{{time}}` formats. This blocks.
fn template_formats(root: &Path) -> Result<(String, String)> {
    let settings = read_json(root, ".obsidian/templates.json")?;
    let text = |key: &str, default: &str| {
        settings
            .as_ref()
            .and_then(|s| s.get(key))
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(default)
            .to_string()
    };
    Ok((
        text("dateFormat", "YYYY-MM-DD"),
        text("timeFormat", "HH:mm"),
    ))
}

/// What a new note's template is filled with.
struct Filling<'a> {
    period: Period,
    /// The first day of the note's period.
    start: NaiveDate,
    now: NaiveDateTime,
    /// The note's vault-relative path.
    path: &'a str,
    /// The format that names the note.
    note_format: &'a str,
    /// The Templates plugin's `{{date}}` and `{{time}}` formats.
    formats: (String, String),
    /// Whether the Periodic Notes plugin creates the note, rather than the
    /// core Daily notes plugin.
    periodic_notes: bool,
    week: WeekRules,
}

impl Filling<'_> {
    fn format(&self, at: NaiveDateTime, pattern: &str) -> Result<String> {
        format_in(at, pattern, self.week).map_err(Error::validation_error)
    }

    /// The value of one `{{...}}` variable, or `None` to leave it as
    /// written, as Obsidian leaves a variable it doesn't know.
    fn variable(&self, inner: &str) -> Result<Option<String>> {
        let at = self.start.and_time(self.now.time());
        let title = self
            .path
            .rsplit('/')
            .next()
            .unwrap_or(self.path)
            .trim_end_matches(".md");
        let (name, custom) = match inner.split_once(':') {
            Some((name, fmt)) => (name.trim(), Some(fmt)),
            None => (inner.trim(), None),
        };
        if self.periodic_notes {
            return self.periodic_notes_variable(name, custom, at, title);
        }
        let name = name.to_lowercase();
        let (date_format, time_format) = &self.formats;
        Ok(match (name.as_str(), self.period) {
            ("title", _) => Some(title.to_string()),
            ("date", _) => Some(self.format(at, custom.unwrap_or(date_format))?),
            ("time", _) => Some(self.format(self.now, custom.unwrap_or(time_format))?),
            ("yesterday", Period::Daily) => {
                Some(self.format(at - Days::new(1), custom.unwrap_or(self.note_format))?)
            }
            ("tomorrow", Period::Daily) => {
                Some(self.format(at + Days::new(1), custom.unwrap_or(self.note_format))?)
            }
            _ => None,
        })
    }

    /// A variable as obsidian-daily-notes-interface, which the Periodic
    /// Notes plugin creates notes with, fills it. `written` keeps its case,
    /// because an offset's `M` (months) and `m` (minutes) differ.
    fn periodic_notes_variable(
        &self,
        written: &str,
        custom: Option<&str>,
        at: NaiveDateTime,
        title: &str,
    ) -> Result<Option<String>> {
        let custom = custom.map(str::trim);
        let name = written.to_lowercase();
        let name = name.as_str();
        if name == "title" && custom.is_none() {
            return Ok(Some(title.to_string()));
        }
        // A daily note's bare `{{time}}` is the clock time; every other
        // `{{date}}` and `{{time}}` is the note's date at the clock's time,
        // offset if asked, in the given format or the note's own.
        if name == "time" && custom.is_none() && self.period == Period::Daily {
            return Ok(Some(self.format(self.now, "HH:mm")?));
        }
        if (name.starts_with("date") || name.starts_with("time"))
            && let Some(offset) = written.get(4..)
        {
            let Some(shifted) = shift(at, offset.trim()) else {
                return Ok(None);
            };
            let shifted = shifted?;
            return Ok(Some(
                self.format(shifted, custom.unwrap_or(self.note_format))?,
            ));
        }
        if self.period == Period::Daily && custom.is_none() {
            let day = match name {
                "yesterday" => at - Days::new(1),
                "tomorrow" => at + Days::new(1),
                _ => return Ok(None),
            };
            return Ok(Some(self.format(day, self.note_format)?));
        }
        // `{{monday:FORMAT}}` in a weekly note: that day of the note's week,
        // which starts on the note's own first day.
        if self.period == Period::Weekly
            && let (Some(day), Some(pattern)) = (weekday_offset(name), custom)
        {
            let start_day = u64::from(self.start.weekday().num_days_from_sunday());
            let offset = (day + 7 - start_day) % 7;
            let date = (self.start + Days::new(offset)).and_time(self.now.time());
            return Ok(Some(self.format(date, pattern)?));
        }
        Ok(None)
    }
}

/// `at` moved by an offset such as `+1d`, `-2w` or `+3M` (empty for none),
/// the way moment's `add` reads the unit: `M` months, `m` minutes. `None`
/// when the text isn't an offset, so the variable is left as written.
fn shift(at: NaiveDateTime, offset: &str) -> Option<Result<NaiveDateTime>> {
    if offset.is_empty() {
        return Some(Ok(at));
    }
    let unit = offset.chars().last()?;
    let amount: i64 = offset[..offset.len() - unit.len_utf8()].parse().ok()?;
    if !offset.starts_with(['+', '-']) {
        return None;
    }
    let out_of_range = || Error::validation_error(format!("the offset {offset} is out of range"));
    let months = |count: i64| {
        let months = chrono::Months::new(u32::try_from(count.unsigned_abs()).ok()?);
        if count >= 0 {
            at.checked_add_months(months)
        } else {
            at.checked_sub_months(months)
        }
    };
    let span = |seconds: i64| {
        amount
            .checked_mul(seconds)
            .and_then(chrono::TimeDelta::try_seconds)
            .and_then(|delta| at.checked_add_signed(delta))
    };
    let shifted = match unit {
        'y' | 'Y' => amount.checked_mul(12).and_then(months),
        'q' | 'Q' => amount.checked_mul(3).and_then(months),
        'M' => months(amount),
        'w' | 'W' => span(7 * 86_400),
        'd' | 'D' => span(86_400),
        'h' | 'H' => span(3_600),
        'm' => span(60),
        's' | 'S' => span(1),
        _ => return None,
    };
    Some(shifted.ok_or_else(out_of_range))
}

/// `template` with its variables filled. A variable this doesn't know is
/// left as written, as Obsidian leaves it.
fn fill_template(template: &str, filling: &Filling<'_>) -> Result<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find("}}") else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let inner = &rest[open + 2..open + close];
        match filling.variable(inner)? {
            Some(filled) => out.push_str(&filled),
            None => out.push_str(&rest[open..open + close + 2]),
        }
        rest = &rest[open + close + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

fn weekday_offset(name: &str) -> Option<u64> {
    [
        "sunday",
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
    ]
    .iter()
    .position(|day| *day == name)
    .map(|i| i as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use turbovault_core::{ConfigProfile, VaultConfig};

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn write(root: &Path, path: &str, content: &str) {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, content).unwrap();
    }

    async fn manager(root: &Path) -> Arc<VaultManager> {
        let mut config = ConfigProfile::Development.create_config();
        config.vaults = vec![VaultConfig::builder("v", root).build().unwrap()];
        let manager = Arc::new(VaultManager::new(config).unwrap());
        manager.initialize().await.unwrap();
        manager
    }

    #[test]
    fn defaults_without_settings() {
        let dir = TempDir::new().unwrap();
        let settings = settings(dir.path(), Period::Weekly).unwrap();
        assert_eq!(settings.source, "default");
        let start = period_start(Period::Weekly, day(2026, 10, 15), &settings.format);
        assert_eq!(start, day(2026, 10, 11));
        assert_eq!(note_path(&settings, start).unwrap(), "2026-W42.md");
        let quarter = period_start(Period::Quarterly, day(2026, 11, 30), "YYYY-[Q]Q");
        assert_eq!(quarter, day(2026, 10, 1));
    }

    #[test]
    fn core_daily_notes_settings() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            ".obsidian/daily-notes.json",
            r#"{"folder":"Journal/","format":"YYYY/MM/YYYY-MM-DD","template":"Templates/Daily"}"#,
        );
        let settings = settings(dir.path(), Period::Daily).unwrap();
        assert_eq!(settings.source, "daily-notes");
        assert_eq!(settings.template.as_deref(), Some("Templates/Daily.md"));
        assert_eq!(
            note_path(&settings, day(2026, 10, 13)).unwrap(),
            "Journal/2026/10/2026-10-13.md"
        );
        // Monthly notes have no core settings.
        assert_eq!(settings_source(dir.path(), Period::Monthly), "default");
    }

    fn settings_source(root: &Path, period: Period) -> &'static str {
        settings(root, period).unwrap().source
    }

    #[test]
    fn periodic_notes_plugin_wins_when_enabled() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            ".obsidian/daily-notes.json",
            r#"{"folder":"Core"}"#,
        );
        write(
            dir.path(),
            ".obsidian/plugins/periodic-notes/data.json",
            r#"{"daily":{"enabled":true,"folder":"Plugin","format":"","template":""},
                "weekly":{"enabled":false,"folder":"Weeks","format":"GGGG-[W]WW"}}"#,
        );
        assert_eq!(settings_source(dir.path(), Period::Daily), "daily-notes");
        write(
            dir.path(),
            ".obsidian/community-plugins.json",
            r#"["periodic-notes"]"#,
        );
        let daily = settings(dir.path(), Period::Daily).unwrap();
        assert_eq!(
            (daily.source, daily.folder.as_str()),
            ("periodic-notes", "Plugin")
        );
        assert_eq!(daily.format, "YYYY-MM-DD");
        // A period the plugin has turned off falls back to the defaults.
        assert_eq!(settings_source(dir.path(), Period::Weekly), "default");
    }

    #[test]
    fn broken_settings_are_an_error() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), ".obsidian/daily-notes.json", "{not json");
        let error = settings(dir.path(), Period::Daily).unwrap_err();
        assert!(
            error.to_string().contains(".obsidian/daily-notes.json"),
            "{error}"
        );
    }

    #[test]
    fn templates_fill_obsidian_variables() {
        let now = day(2026, 10, 13).and_hms_opt(9, 5, 0).unwrap();
        let filling = |period, start, path, note_format, periodic_notes| Filling {
            period,
            start,
            now,
            path,
            note_format,
            formats: ("YYYY-MM-DD".to_string(), "HH:mm".to_string()),
            periodic_notes,
            week: WeekRules::US,
        };
        let daily = fill_template(
            "# {{title}}\n{{date:dddd}} at {{time}}\n<< {{yesterday}} | {{tomorrow}} >> {{unknown}}",
            &filling(
                Period::Daily,
                day(2026, 10, 13),
                "Journal/2026-10-13.md",
                "YYYY-MM-DD",
                false,
            ),
        )
        .unwrap();
        assert_eq!(
            daily,
            "# 2026-10-13\nTuesday at 09:05\n<< 2026-10-12 | 2026-10-14 >> {{unknown}}"
        );
        // A Sunday-start locale week: its Sunday comes first.
        let weekly = fill_template(
            "{{monday:MMM D}} to {{sunday:MMM D}}, {{sunday}}",
            &filling(
                Period::Weekly,
                day(2026, 10, 11),
                "2026-W42.md",
                "gggg-[W]ww",
                true,
            ),
        )
        .unwrap();
        assert_eq!(weekly, "Oct 12 to Oct 11, {{sunday}}");
    }

    #[tokio::test]
    async fn creates_from_the_template_once() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            ".obsidian/daily-notes.json",
            r#"{"folder":"Daily","template":"Templates/Day"}"#,
        );
        write(
            dir.path(),
            "Templates/Day.md",
            "# {{title}}\n\n- [ ] plan\n",
        );
        let manager = manager(dir.path()).await;
        let now = day(2026, 10, 13).and_hms_opt(8, 0, 0).unwrap();

        let missing =
            get_periodic_note(&manager, Period::Daily, day(2026, 10, 13), now, false, "m")
                .await
                .unwrap();
        assert!(!missing.exists && missing.content.is_none());
        assert_eq!(missing.path, "Daily/2026-10-13.md");

        let created = get_periodic_note(&manager, Period::Daily, day(2026, 10, 13), now, true, "m")
            .await
            .unwrap();
        assert!(created.created && created.exists);
        assert_eq!(
            created.content.as_deref(),
            Some("# 2026-10-13\n\n- [ ] plan\n")
        );

        let again = get_periodic_note(&manager, Period::Daily, day(2026, 10, 13), now, true, "m")
            .await
            .unwrap();
        assert!(again.exists && !again.created);
        assert_eq!(again.hash, created.hash);
    }

    #[tokio::test]
    async fn a_missing_template_is_not_found() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            ".obsidian/daily-notes.json",
            r#"{"template":"Templates/Gone"}"#,
        );
        let manager = manager(dir.path()).await;
        let now = day(2026, 10, 13).and_hms_opt(8, 0, 0).unwrap();
        let error = get_periodic_note(&manager, Period::Daily, day(2026, 10, 13), now, true, "m")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Templates/Gone.md"), "{error}");
    }
}
