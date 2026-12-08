//! Zone names from calendar data: IANA identifiers and the Windows names that
//! Exchange and Outlook still write.

use chrono_tz::Tz;

/// Windows zone name to the IANA zone CLDR picks for its default territory.
const WINDOWS: &[(&str, &str)] = &[
    ("Dateline Standard Time", "Etc/GMT+12"),
    ("UTC-11", "Etc/GMT+11"),
    ("Hawaiian Standard Time", "Pacific/Honolulu"),
    ("Alaskan Standard Time", "America/Anchorage"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("Pacific Standard Time (Mexico)", "America/Tijuana"),
    ("US Mountain Standard Time", "America/Phoenix"),
    ("Mountain Standard Time", "America/Denver"),
    ("Central America Standard Time", "America/Guatemala"),
    ("Central Standard Time", "America/Chicago"),
    ("Central Standard Time (Mexico)", "America/Mexico_City"),
    ("Canada Central Standard Time", "America/Regina"),
    ("SA Pacific Standard Time", "America/Bogota"),
    ("Eastern Standard Time", "America/New_York"),
    ("US Eastern Standard Time", "America/Indiana/Indianapolis"),
    ("Venezuela Standard Time", "America/Caracas"),
    ("Atlantic Standard Time", "America/Halifax"),
    ("SA Western Standard Time", "America/La_Paz"),
    ("Pacific SA Standard Time", "America/Santiago"),
    ("Newfoundland Standard Time", "America/St_Johns"),
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("Argentina Standard Time", "America/Buenos_Aires"),
    ("SA Eastern Standard Time", "America/Cayenne"),
    ("Greenland Standard Time", "America/Godthab"),
    ("Mid-Atlantic Standard Time", "Etc/GMT+2"),
    ("Azores Standard Time", "Atlantic/Azores"),
    ("Cape Verde Standard Time", "Atlantic/Cape_Verde"),
    ("UTC", "UTC"),
    ("GMT Standard Time", "Europe/London"),
    ("Greenwich Standard Time", "Atlantic/Reykjavik"),
    ("Morocco Standard Time", "Africa/Casablanca"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("Romance Standard Time", "Europe/Paris"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("W. Central Africa Standard Time", "Africa/Lagos"),
    ("Namibia Standard Time", "Africa/Windhoek"),
    ("GTB Standard Time", "Europe/Bucharest"),
    ("Middle East Standard Time", "Asia/Beirut"),
    ("Egypt Standard Time", "Africa/Cairo"),
    ("E. Europe Standard Time", "Europe/Chisinau"),
    ("Syria Standard Time", "Asia/Damascus"),
    ("West Bank Standard Time", "Asia/Hebron"),
    ("South Africa Standard Time", "Africa/Johannesburg"),
    ("FLE Standard Time", "Europe/Kiev"),
    ("Israel Standard Time", "Asia/Jerusalem"),
    ("Turkey Standard Time", "Europe/Istanbul"),
    ("Arabic Standard Time", "Asia/Baghdad"),
    ("Arab Standard Time", "Asia/Riyadh"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("E. Africa Standard Time", "Africa/Nairobi"),
    ("Iran Standard Time", "Asia/Tehran"),
    ("Arabian Standard Time", "Asia/Dubai"),
    ("Azerbaijan Standard Time", "Asia/Baku"),
    ("Georgian Standard Time", "Asia/Tbilisi"),
    ("Caucasus Standard Time", "Asia/Yerevan"),
    ("Afghanistan Standard Time", "Asia/Kabul"),
    ("West Asia Standard Time", "Asia/Tashkent"),
    ("Pakistan Standard Time", "Asia/Karachi"),
    ("India Standard Time", "Asia/Calcutta"),
    ("Sri Lanka Standard Time", "Asia/Colombo"),
    ("Nepal Standard Time", "Asia/Katmandu"),
    ("Central Asia Standard Time", "Asia/Almaty"),
    ("Bangladesh Standard Time", "Asia/Dhaka"),
    ("Myanmar Standard Time", "Asia/Rangoon"),
    ("SE Asia Standard Time", "Asia/Bangkok"),
    ("China Standard Time", "Asia/Shanghai"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("Taipei Standard Time", "Asia/Taipei"),
    ("W. Australia Standard Time", "Australia/Perth"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("Korea Standard Time", "Asia/Seoul"),
    ("Cen. Australia Standard Time", "Australia/Adelaide"),
    ("AUS Central Standard Time", "Australia/Darwin"),
    ("E. Australia Standard Time", "Australia/Brisbane"),
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("Tasmania Standard Time", "Australia/Hobart"),
    ("West Pacific Standard Time", "Pacific/Port_Moresby"),
    ("Central Pacific Standard Time", "Pacific/Guadalcanal"),
    ("New Zealand Standard Time", "Pacific/Auckland"),
    ("Tonga Standard Time", "Pacific/Tongatapu"),
    ("Samoa Standard Time", "Pacific/Apia"),
    ("Aleutian Standard Time", "America/Adak"),
    ("Altai Standard Time", "Asia/Barnaul"),
    ("Astrakhan Standard Time", "Europe/Astrakhan"),
    ("Aus Central W. Standard Time", "Australia/Eucla"),
    ("Bahia Standard Time", "America/Bahia"),
    ("Belarus Standard Time", "Europe/Minsk"),
    ("Bougainville Standard Time", "Pacific/Bougainville"),
    ("Cuba Standard Time", "America/Havana"),
    ("Easter Island Standard Time", "Pacific/Easter"),
    ("Haiti Standard Time", "America/Port-au-Prince"),
    ("Kaliningrad Standard Time", "Europe/Kaliningrad"),
    ("Libya Standard Time", "Africa/Tripoli"),
    ("Lord Howe Standard Time", "Australia/Lord_Howe"),
    ("Magadan Standard Time", "Asia/Magadan"),
    ("Marquesas Standard Time", "Pacific/Marquesas"),
    ("Mauritius Standard Time", "Indian/Mauritius"),
    ("Mongolia Standard Time", "Asia/Ulaanbaatar"),
    ("Ulaanbaatar Standard Time", "Asia/Ulaanbaatar"),
    ("W. Mongolia Standard Time", "Asia/Hovd"),
    ("N. Central Asia Standard Time", "Asia/Novosibirsk"),
    ("North Asia East Standard Time", "Asia/Irkutsk"),
    ("North Asia Standard Time", "Asia/Krasnoyarsk"),
    ("North Korea Standard Time", "Asia/Pyongyang"),
    ("Omsk Standard Time", "Asia/Omsk"),
    ("Paraguay Standard Time", "America/Asuncion"),
    ("Qyzylorda Standard Time", "Asia/Qyzylorda"),
    ("Russia Time Zone 3", "Europe/Samara"),
    ("Russia Time Zone 10", "Asia/Srednekolymsk"),
    ("Russia Time Zone 11", "Asia/Kamchatka"),
    ("Saint Pierre Standard Time", "America/Miquelon"),
    ("Sakhalin Standard Time", "Asia/Sakhalin"),
    ("Sao Tome Standard Time", "Africa/Sao_Tome"),
    ("Saratov Standard Time", "Europe/Saratov"),
    ("Sudan Standard Time", "Africa/Khartoum"),
    ("South Sudan Standard Time", "Africa/Juba"),
    ("Tocantins Standard Time", "America/Araguaina"),
    ("Tomsk Standard Time", "Asia/Tomsk"),
    ("Transbaikal Standard Time", "Asia/Chita"),
    ("Turks And Caicos Standard Time", "America/Grand_Turk"),
    ("UTC+12", "Etc/GMT-12"),
    ("UTC+13", "Etc/GMT-13"),
    ("UTC-02", "Etc/GMT+2"),
    ("UTC-08", "Etc/GMT+8"),
    ("UTC-09", "Etc/GMT+9"),
    ("Vladivostok Standard Time", "Asia/Vladivostok"),
    ("Volgograd Standard Time", "Europe/Volgograd"),
    ("Yakutsk Standard Time", "Asia/Yakutsk"),
    ("Yukon Standard Time", "America/Whitehorse"),
    ("Montevideo Standard Time", "America/Montevideo"),
    ("Kamchatka Standard Time", "Asia/Kamchatka"),
    ("Line Islands Standard Time", "Pacific/Kiritimati"),
    ("Chatham Islands Standard Time", "Pacific/Chatham"),
    ("Fiji Standard Time", "Pacific/Fiji"),
    ("Norfolk Standard Time", "Pacific/Norfolk"),
    ("Magallanes Standard Time", "America/Punta_Arenas"),
    ("Central Brazilian Standard Time", "America/Cuiaba"),
    ("Eastern Standard Time (Mexico)", "America/Cancun"),
    ("Mountain Standard Time (Mexico)", "America/Mazatlan"),
    ("Jordan Standard Time", "Asia/Amman"),
];

/// The IANA spelling of a zone name; Windows names and a leading solidus
/// (RFC 5545's globally unique form) are accepted.
pub(crate) fn iana_name(name: &str) -> String {
    let trimmed = name.trim().trim_start_matches('/');
    let candidate = trimmed
        .strip_prefix("Customized Time Zone/")
        .unwrap_or(trimmed);
    if candidate == "GMT" {
        return "UTC".into();
    }
    WINDOWS
        .iter()
        .find(|(windows, _)| windows.eq_ignore_ascii_case(candidate))
        .map_or_else(|| candidate.to_string(), |(_, iana)| (*iana).to_string())
}

/// The zone a name stands for, if the tz database knows it.
pub(crate) fn iana(name: &str) -> Option<Tz> {
    iana_name(name).parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_names_resolve_to_a_known_zone() {
        for (windows, iana_name) in WINDOWS {
            assert!(
                iana_name.parse::<Tz>().is_ok(),
                "{windows} -> {iana_name} is not a tz database zone"
            );
        }
        assert_eq!(
            iana("W. Europe Standard Time"),
            Some(chrono_tz::Europe::Berlin)
        );
        assert_eq!(iana("Europe/Paris"), Some(chrono_tz::Europe::Paris));
        assert_eq!(iana("Nowhere Standard Time"), None);
        // Zones the first table lacked, among them the one a review found.
        for name in [
            "Lord Howe Standard Time",
            "Aus Central W. Standard Time",
            "Chatham Islands Standard Time",
            "Easter Island Standard Time",
            "Russia Time Zone 3",
            "Sudan Standard Time",
            "Yukon Standard Time",
        ] {
            assert!(iana(name).is_some(), "{name}");
        }
        assert_eq!(
            iana("Lord Howe Standard Time"),
            Some(chrono_tz::Australia::Lord_Howe)
        );
    }
}
