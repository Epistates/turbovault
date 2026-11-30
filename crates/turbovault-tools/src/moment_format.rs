//! Dates formatted with moment.js format strings, the way Obsidian names
//! daily and periodic notes and fills `{{date:...}}` in templates.
//!
//! Follows moment's token table (<https://momentjs.com/docs/#/displaying/format/>)
//! in its default `en` locale: English names, and the long date formats
//! (`L`, `LL`, `LLL`, `LLLL`, `LT`, `LTS` and the lowercase `l` forms) as
//! `en` spells them. Locale weeks (`gggg`, `ww`, `e`) follow [`WeekRules`]:
//! [`format()`] uses moment's `en` rules, where a week starts on Sunday and
//! week 1 is the week holding January 1, and [`format_in`] takes another
//! locale's. Text in `[brackets]` is literal, and characters that start no
//! token are copied. A moment token this module doesn't implement (ordinals
//! other than `Do`, fractional seconds, time zones, the era and `k` hours)
//! is an error naming it, so a note is never given a wrong name.
//!
//! A date-time given here is wall-clock time on this machine, so `X` and
//! `x` (Unix seconds and milliseconds) are the instant that local time
//! names.

use chrono::{Datelike, NaiveDate, NaiveDateTime, TimeZone, Timelike, Weekday};

/// How a moment locale numbers its weeks: the day a week starts on (`dow`,
/// 0 for Sunday through 6 for Saturday) and moment's `doy`, which picks
/// week 1: the week holding January `7 + dow - doy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WeekRules {
    /// The first day of the week, 0 (Sunday) to 6 (Saturday).
    pub dow: u32,
    /// moment's `doy`: week 1 is the week holding January `7 + dow - doy`.
    pub doy: u32,
}

impl WeekRules {
    /// moment's `en` locale, the one Obsidian uses in English: weeks start
    /// on Sunday and week 1 holds January 1.
    pub const US: Self = Self { dow: 0, doy: 6 };

    /// Weeks that start on `dow` (0 for Sunday) with moment's `doy`. `None`
    /// unless `dow` is 0 to 6 and `doy` is `dow` to `dow + 6`, which keeps
    /// week 1's January day between 1 and 7.
    pub fn new(dow: u32, doy: u32) -> Option<Self> {
        (dow < 7 && (dow..dow + 7).contains(&doy)).then_some(Self { dow, doy })
    }

    /// The week rules of a moment locale (`en-gb`, `de`, `pt-br`), for the
    /// locales whose rules this knows; `None` for any other.
    pub fn for_locale(locale: &str) -> Option<Self> {
        let locale = locale.trim().to_ascii_lowercase().replace('_', "-");
        let (dow, doy) = match locale.as_str() {
            "en" | "en-us" | "en-ca" | "fr-ca" | "pt-br" | "ja" | "ko" | "he" | "zh-tw"
            | "zh-hk" => (0, 6),
            "en-gb" | "en-ie" | "en-nz" | "de" | "de-at" | "de-ch" | "fr" | "fr-ch" | "es"
            | "it" | "nl" | "nl-be" | "pt" | "ru" | "pl" | "sv" | "da" | "nb" | "nn" | "fi"
            | "cs" | "sk" | "hu" | "zh-cn" => (1, 4),
            "uk" | "tr" => (1, 7),
            _ => return None,
        };
        Some(Self { dow, doy })
    }

    /// The same rules with weeks starting on `dow` instead, the way
    /// moment's `updateLocale` with only `dow` changes them.
    pub fn starting_on(self, dow: u32) -> Self {
        Self {
            dow: dow % 7,
            ..self
        }
    }
}

impl Default for WeekRules {
    fn default() -> Self {
        Self::US
    }
}

/// Every moment token, longest first so the longest match wins, and whether
/// this module renders it.
const TOKENS: &[(&str, bool)] = &[
    ("YYYYYY", false),
    ("NNNNN", false),
    ("SSSSSSSSS", false),
    ("SSSSSSSS", false),
    ("SSSSSSS", false),
    ("SSSSSS", false),
    ("SSSSS", false),
    ("LLLL", true),
    ("llll", true),
    ("YYYY", true),
    ("gggg", true),
    ("GGGG", true),
    ("MMMM", true),
    ("dddd", true),
    ("DDDD", true),
    ("DDDo", false),
    ("NNNN", false),
    ("SSSS", false),
    ("LLL", true),
    ("lll", true),
    ("LTS", true),
    ("MMM", true),
    ("ddd", true),
    ("DDD", true),
    ("NNN", false),
    ("SSS", false),
    ("LL", true),
    ("ll", true),
    ("LT", true),
    ("YY", true),
    ("gg", true),
    ("GG", true),
    ("MM", true),
    ("DD", true),
    ("dd", true),
    ("ww", true),
    ("WW", true),
    ("HH", true),
    ("hh", true),
    ("mm", true),
    ("ss", true),
    ("Do", true),
    ("Mo", false),
    ("Qo", false),
    ("do", false),
    ("wo", false),
    ("Wo", false),
    ("kk", false),
    ("zz", false),
    ("ZZ", false),
    ("NN", false),
    ("SS", false),
    ("Y", true),
    ("M", true),
    ("Q", true),
    ("D", true),
    ("d", true),
    ("e", true),
    ("E", true),
    ("w", true),
    ("W", true),
    ("A", true),
    ("a", true),
    ("H", true),
    ("h", true),
    ("m", true),
    ("s", true),
    ("X", true),
    ("x", true),
    ("L", true),
    ("l", true),
    ("y", false),
    ("k", false),
    ("S", false),
    ("z", false),
    ("Z", false),
    ("N", false),
];

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// `at` formatted with the moment format `pattern`, numbering locale weeks
/// by moment's `en` rules.
pub fn format(at: NaiveDateTime, pattern: &str) -> Result<String, String> {
    format_in(at, pattern, WeekRules::US)
}

/// moment's `en` spelling of a long date format token.
fn long_date_format(token: &str) -> Option<&'static str> {
    Some(match token {
        "LT" => "h:mm A",
        "LTS" => "h:mm:ss A",
        "L" => "MM/DD/YYYY",
        "LL" => "MMMM D, YYYY",
        "LLL" => "MMMM D, YYYY h:mm A",
        "LLLL" => "dddd, MMMM D, YYYY h:mm A",
        "l" => "M/D/YYYY",
        "ll" => "MMM D, YYYY",
        "lll" => "MMM D, YYYY h:mm A",
        "llll" => "ddd, MMM D, YYYY h:mm A",
        _ => return None,
    })
}

/// `at` formatted with the moment format `pattern`, numbering locale weeks
/// (`gggg`, `gg`, `ww`, `w`, `e`) by `week`.
pub fn format_in(at: NaiveDateTime, pattern: &str, week: WeekRules) -> Result<String, String> {
    let date = at.date();
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(c) = rest.chars().next() {
        if c == '[' {
            match rest[1..].find(']') {
                Some(end) => {
                    out.push_str(&rest[1..1 + end]);
                    rest = &rest[end + 2..];
                }
                None => {
                    out.push_str(rest);
                    rest = "";
                }
            }
            continue;
        }
        let Some(&(token, supported)) = TOKENS.iter().find(|(token, _)| rest.starts_with(token))
        else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        };
        if !supported {
            return Err(format!(
                "the date format {pattern:?} uses the moment token {token:?}, which TurboVault doesn't support"
            ));
        }
        match long_date_format(token) {
            Some(expanded) => out.push_str(&format_in(at, expanded, week)?),
            None => out.push_str(&render(token, at, date, week)),
        }
        rest = &rest[token.len()..];
    }
    Ok(out)
}

fn render(token: &str, at: NaiveDateTime, date: NaiveDate, week: WeekRules) -> String {
    let weekday = date.weekday();
    let (locale_year, locale_week) = locale_week_in(date, week);
    let iso = date.iso_week();
    let hour12 = match at.hour() % 12 {
        0 => 12,
        h => h,
    };
    match token {
        "YYYY" | "Y" => date.year().to_string(),
        "YY" => format!("{:02}", date.year().rem_euclid(100)),
        "gggg" => locale_year.to_string(),
        "gg" => format!("{:02}", locale_year.rem_euclid(100)),
        "GGGG" => iso.year().to_string(),
        "GG" => format!("{:02}", iso.year().rem_euclid(100)),
        "Q" => (date.month0() / 3 + 1).to_string(),
        "MMMM" => MONTHS[date.month0() as usize].to_string(),
        "MMM" => MONTHS[date.month0() as usize][..3].to_string(),
        "MM" => format!("{:02}", date.month()),
        "M" => date.month().to_string(),
        "DDDD" => format!("{:03}", date.ordinal()),
        "DDD" => date.ordinal().to_string(),
        "DD" => format!("{:02}", date.day()),
        "D" => date.day().to_string(),
        "Do" => ordinal(date.day()),
        "dddd" => weekday_name(weekday).to_string(),
        "ddd" => weekday_name(weekday)[..3].to_string(),
        "dd" => weekday_name(weekday)[..2].to_string(),
        "d" => weekday.num_days_from_sunday().to_string(),
        "e" => ((weekday.num_days_from_sunday() + 7 - week.dow) % 7).to_string(),
        "E" => weekday.number_from_monday().to_string(),
        "ww" => format!("{locale_week:02}"),
        "w" => locale_week.to_string(),
        "WW" => format!("{:02}", iso.week()),
        "W" => iso.week().to_string(),
        "HH" => format!("{:02}", at.hour()),
        "H" => at.hour().to_string(),
        "hh" => format!("{hour12:02}"),
        "h" => hour12.to_string(),
        "mm" => format!("{:02}", at.minute()),
        "m" => at.minute().to_string(),
        "ss" => format!("{:02}", at.second()),
        "s" => at.second().to_string(),
        "A" => if at.hour() < 12 { "AM" } else { "PM" }.to_string(),
        "a" => if at.hour() < 12 { "am" } else { "pm" }.to_string(),
        "X" => unix_millis(at).div_euclid(1000).to_string(),
        "x" => unix_millis(at).to_string(),
        _ => String::new(),
    }
}

/// The instant the local wall-clock time `at` names, in Unix milliseconds.
/// A time skipped by a daylight-saving change counts at the offset in force
/// just before it.
fn unix_millis(at: NaiveDateTime) -> i64 {
    match chrono::Local.from_local_datetime(&at) {
        chrono::LocalResult::Single(local) | chrono::LocalResult::Ambiguous(local, _) => {
            local.timestamp_millis()
        }
        chrono::LocalResult::None => {
            let offset = chrono::Local
                .offset_from_utc_datetime(&at)
                .local_minus_utc();
            at.and_utc().timestamp_millis() - i64::from(offset) * 1000
        }
    }
}

/// The `en` locale's week-year and week of `date`: weeks start on Sunday,
/// and week 1 is the one holding January 1.
pub fn locale_week(date: NaiveDate) -> (i32, u32) {
    locale_week_in(date, WeekRules::US)
}

/// The week-year and week of `date` under `week`, as moment's `gggg` and
/// `ww` number them.
pub fn locale_week_in(date: NaiveDate, week: WeekRules) -> (i32, u32) {
    let week_start = start_of_locale_week_in(date, week);
    // The week belongs to the year of its January `7 + dow - doy`-th day's
    // week: the year whose week 1 starts on or before it, latest first.
    for year in [date.year() + 1, date.year(), date.year() - 1] {
        let first = first_week_start(year, week);
        if first <= week_start {
            let number = (week_start - first).num_days() / 7 + 1;
            return (year, number as u32);
        }
    }
    (date.year(), 1)
}

/// The first day of week 1 of `year` under `week`.
fn first_week_start(year: i32, week: WeekRules) -> NaiveDate {
    let anchor_day = 7 + week.dow - week.doy;
    let anchor =
        NaiveDate::from_ymd_opt(year, 1, anchor_day.clamp(1, 31)).unwrap_or(NaiveDate::MIN);
    start_of_locale_week_in(anchor, week)
}

/// The Sunday on or before `date`.
pub fn start_of_locale_week(date: NaiveDate) -> NaiveDate {
    start_of_locale_week_in(date, WeekRules::US)
}

/// The first day of `date`'s week under `week`: the `week.dow` day on or
/// before it.
pub fn start_of_locale_week_in(date: NaiveDate, week: WeekRules) -> NaiveDate {
    let back = (date.weekday().num_days_from_sunday() + 7 - week.dow) % 7;
    date - chrono::Days::new(u64::from(back))
}

/// Whether `pattern` numbers weeks the ISO way (`W`, `GGGG`, `E`), whose
/// weeks start on Monday.
pub fn uses_iso_weeks(pattern: &str) -> bool {
    let mut literal = false;
    pattern.chars().any(|c| match c {
        '[' => {
            literal = true;
            false
        }
        ']' => {
            literal = false;
            false
        }
        'W' | 'G' | 'E' => !literal,
        _ => false,
    })
}

fn weekday_name(weekday: Weekday) -> &'static str {
    match weekday {
        Weekday::Mon => "Monday",
        Weekday::Tue => "Tuesday",
        Weekday::Wed => "Wednesday",
        Weekday::Thu => "Thursday",
        Weekday::Fri => "Friday",
        Weekday::Sat => "Saturday",
        Weekday::Sun => "Sunday",
    }
}

fn ordinal(day: u32) -> String {
    let suffix = match (day % 10, day % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{day}{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(h, min, 5)
            .unwrap()
    }

    #[test]
    fn formats_the_tokens_vaults_name_notes_with() {
        let t = at(2026, 10, 13, 14, 7);
        for (pattern, expected) in [
            ("YYYY-MM-DD", "2026-10-13"),
            ("dddd, MMMM Do YYYY", "Tuesday, October 13th 2026"),
            ("ddd D MMM YY", "Tue 13 Oct 26"),
            ("YYYY/MM/YYYY-MM-DD", "2026/10/2026-10-13"),
            ("YYYY-[Q]Q", "2026-Q4"),
            ("gggg-[W]ww", "2026-W42"),
            ("GGGG-[W]WW", "2026-W42"),
            ("HH:mm", "14:07"),
            ("h:mm A", "2:07 PM"),
            ("DDDD [days in]", "286 days in"),
            ("[YYYY] YYYY", "YYYY 2026"),
            ("YYYYMMDDTHHmmss", "20261013T140705"),
        ] {
            assert_eq!(format(t, pattern).unwrap(), expected, "{pattern}");
        }
    }

    #[test]
    fn locale_and_iso_weeks_differ_where_they_should() {
        // 2027-01-01 is a Friday: in the en locale its week (from Sunday
        // 2026-12-27) is week 1 of 2027; by ISO it's week 53 of 2026.
        let t = at(2027, 1, 1, 0, 0);
        assert_eq!(format(t, "gggg-[W]ww").unwrap(), "2027-W01");
        assert_eq!(format(t, "GGGG-[W]WW").unwrap(), "2026-W53");
        // A Sunday starts a locale week but ends an ISO one.
        let sunday = at(2026, 10, 18, 0, 0);
        assert_eq!(format(sunday, "ww WW").unwrap(), "43 42");
    }

    #[test]
    fn long_date_tokens_are_the_en_formats() {
        let t = at(2026, 10, 14, 14, 7);
        for (pattern, expected) in [
            ("L", "10/14/2026"),
            ("LL", "October 14, 2026"),
            ("LLL", "October 14, 2026 2:07 PM"),
            ("LLLL", "Wednesday, October 14, 2026 2:07 PM"),
            ("LT", "2:07 PM"),
            ("LTS", "2:07:05 PM"),
            ("l", "10/14/2026"),
            ("ll", "Oct 14, 2026"),
            ("dddd, LLL", "Wednesday, October 14, 2026 2:07 PM"),
            ("[L] L", "L 10/14/2026"),
        ] {
            assert_eq!(format(t, pattern).unwrap(), expected, "{pattern}");
        }
    }

    #[test]
    fn unix_timestamps_are_the_instant_the_local_time_names() {
        let t = at(2026, 10, 14, 14, 7);
        let local = chrono::Local.from_local_datetime(&t).single().unwrap();
        assert_eq!(format(t, "X").unwrap(), local.timestamp().to_string());
        assert_eq!(
            format(t, "x").unwrap(),
            local.timestamp_millis().to_string()
        );
    }

    #[test]
    fn monday_locales_number_weeks_from_january_4() {
        let gb = WeekRules::for_locale("en-gb").unwrap();
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        // Monday-start, week 1 holds January 4: the ISO week.
        for date in [
            day(2026, 10, 18),
            day(2027, 3, 10),
            day(2027, 1, 1),
            day(2026, 12, 31),
        ] {
            let iso = date.iso_week();
            assert_eq!(locale_week_in(date, gb), (iso.year(), iso.week()), "{date}");
        }
        assert_eq!(
            start_of_locale_week_in(day(2026, 10, 18), gb),
            day(2026, 10, 12)
        );
        assert_eq!(format_in(at(2026, 10, 18, 0, 0), "e", gb).unwrap(), "6");
        // A Monday start with the en `doy`: week 1 holds January 2.
        let us_monday = WeekRules::US.starting_on(1);
        assert_eq!(locale_week_in(day(2027, 1, 1), us_monday), (2027, 1));
        assert_eq!(locale_week_in(day(2027, 1, 4), us_monday), (2027, 2));
        assert_eq!(locale_week_in(day(2023, 1, 1), us_monday), (2022, 53));
        assert_eq!(WeekRules::new(1, 4), Some(gb));
        assert_eq!(WeekRules::new(1, 8), None);
        // en itself still matches the long-standing numbering.
        assert_eq!(locale_week_in(day(2027, 1, 1), WeekRules::US), (2027, 1));
        assert_eq!(locale_week_in(day(2026, 12, 26), WeekRules::US), (2026, 52));
        assert_eq!(WeekRules::for_locale("xx"), None);
    }

    #[test]
    fn refuses_tokens_it_cannot_render() {
        for pattern in ["Mo", "YYYY-MM-DD HH:mm:ss.SSS", "Z", "kk:mm"] {
            let error = format(at(2026, 1, 1, 0, 0), pattern).unwrap_err();
            assert!(error.contains("doesn't support"), "{pattern}: {error}");
        }
    }

    #[test]
    fn ordinals() {
        let days: Vec<String> = [1, 2, 3, 4, 11, 12, 13, 21, 22, 23, 31]
            .into_iter()
            .map(ordinal)
            .collect();
        assert_eq!(
            days,
            [
                "1st", "2nd", "3rd", "4th", "11th", "12th", "13th", "21st", "22nd", "23rd", "31st"
            ]
        );
    }
}
