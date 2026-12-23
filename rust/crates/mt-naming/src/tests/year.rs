//! DIFF-139: the release year a name states.

use crate::{is_exact_title, release_year, YearFit, YearOf};

#[test]
fn diff_139_the_year_in_a_name() {
    use YearOf::{Season, Series, Work};
    for (name, expected) in [
        ("Dune (1984)", Some((1984, Work, true))),
        ("沙丘（2021）", Some((2021, Work, true))),
        ("[2021] 沙丘", Some((2021, Work, true))),
        ("Dune (1984) [2160p]", Some((1984, Work, true))),
        ("Blade Runner 2049 (2017)", Some((2017, Work, true))),
        ("1917 (2019)", Some((2019, Work, true))),
        ("Ocean's 8 (2018)", Some((2018, Work, true))),
        (
            "The.Matrix.1999.1080p.BluRay.x264",
            Some((1999, Work, false)),
        ),
        ("Wonder.Woman.1984.1080p", Some((1984, Work, false))),
        ("Wonder.Woman.1984.2020.1080p", Some((2020, Work, false))),
        ("WALL-E.2008", Some((2008, Work, false))),
        ("Doctor Who (2005)", Some((2005, Work, true))),
        ("Doctor.Who.2005.S04E01.1080p", Some((2005, Series, false))),
        ("Doctor Who (2005) - 4x01", Some((2005, Series, true))),
        ("Show S01 (2019)", Some((2019, Series, true))),
        ("某部剧 第一季 (2019)", Some((2019, Series, true))),
        ("Show S02 (2019)", Some((2019, Season, true))),
        ("Show.S02E05.2019.1080p", Some((2019, Season, false))),
        ("Season 2 (2019)", Some((2019, Season, true))),
        ("某部剧第2季（2019）", Some((2019, Season, true))),
        ("某部剧 2nd Season (2019)", Some((2019, Season, true))),
        ("海贼王 第1085集 (2023)", Some((2023, Season, true))),
        // Part of the title, a range, a date, a resolution.
        ("2001 A Space Odyssey", None),
        ("1917", None),
        ("2021", None),
        ("Blade Runner 2049", None),
        ("Show (2003-2009)", None),
        ("The.Daily.Show.2019.03.04", None),
        ("Show 1080p 1920x1080", None),
        ("沙丘", None),
        ("", None),
    ] {
        let found = release_year(name).map(|found| (found.year, found.of, found.is_bracketed));
        assert_eq!(found, expected, "{name}");
    }
}

#[test]
fn diff_139_one_year_apart_still_fits() {
    for (stated, date, expected) in [
        (Some(1984), "1984-12-14", YearFit::Same),
        (Some(1985), "1984-12-14", YearFit::Near),
        (Some(1983), "1984", YearFit::Near),
        (Some(1986), "1984-12-14", YearFit::Other),
        (Some(1984), "", YearFit::Other),
        (Some(1984), "即将上映", YearFit::Other),
        (None, "1984-12-14", YearFit::Other),
    ] {
        assert_eq!(YearFit::of(stated, date), expected, "{stated:?} {date}");
    }
    assert!(YearFit::Same < YearFit::Near && YearFit::Near < YearFit::Other);
}

#[test]
fn diff_139_exact_titles() {
    for (title, name, expected) in [
        ("沙丘", "沙丘 Dune 2021", true),
        ("Dune", "沙丘 Dune (2021)", true),
        ("沙丘 Dune", "沙丘.Dune.2021", true),
        ("The Matrix", "the matrix", true),
        ("沙丘行星", "沙丘 Dune 2021", false),
        ("Planet Dune", "沙丘 Dune 2021", false),
        ("", "", false),
    ] {
        assert_eq!(is_exact_title(title, name), expected, "{title} / {name}");
    }
}
