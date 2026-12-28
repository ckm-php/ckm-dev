//! Runtime versions in the shapes our builds and official archives ship:
//! dotted numbers with an optional build part, `-ck<N>` or a dated
//! `-YYYYMMDD-NN`, such as `8.5.13-ck3`, `8.5.13-20261227-01` or MySQL's
//! four-part `8.4.13.1-ck1`. This one ordering decides which version is
//! newer, so it decides updates and which version folders are pruned.

/// Our build of an upstream version. The variant order is the ordering:
/// for the same upstream version, any dated build is newer than any
/// `-ck<N>`, which is newer than the bare upstream version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Build {
    /// No build part: an official archive.
    None,
    /// `-ck<N>`, N at least 1.
    Ck(u32),
    /// `-YYYYMMDD-NN`: `date` as the number YYYYMMDD, `number` 1 to 99.
    Dated { date: u32, number: u8 },
}

impl Build {
    /// The build part after the first `-` of a version: `ck3` or
    /// `20261227-01`. `None` for anything else.
    pub fn parse_suffix(suffix: &str) -> Option<Self> {
        if let Some(n) = suffix.strip_prefix("ck") {
            return number(n).filter(|&n| n >= 1).map(Self::Ck);
        }
        let (date, build) = suffix.split_once('-')?;
        if date.len() != 8 || build.len() != 2 || !all_digits(date) || !all_digits(build) {
            return None;
        }
        let date: u32 = date.parse().ok()?;
        let number: u8 = build.parse().ok()?;
        let (month, day) = (date / 100 % 100, date % 100);
        let valid = (1..=12).contains(&month) && (1..=31).contains(&day) && number >= 1;
        valid.then_some(Self::Dated { date, number })
    }

    /// The window's label for the build: "3" for `-ck3`, "2026-12-27" for
    /// `-20261227-01`, "2026-12-27 #2" for `-20261227-02`; `None` without
    /// a build part.
    pub fn label(self) -> Option<String> {
        match self {
            Self::None => None,
            Self::Ck(n) => Some(n.to_string()),
            Self::Dated { date, number } => {
                let day = format!(
                    "{:04}-{:02}-{:02}",
                    date / 10_000,
                    date / 100 % 100,
                    date % 100
                );
                Some(if number > 1 {
                    format!("{day} #{number}")
                } else {
                    day
                })
            }
        }
    }
}

/// One runtime version: 3 or 4 dotted numbers and a [`Build`]. Upstream
/// numbers compare first, then the build.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PatchVersion {
    /// Compared lexicographically, so a four-part refresh outranks its
    /// three-part base.
    numbers: Vec<u32>,
    build: Build,
}

impl PatchVersion {
    /// `None` when the version is not 3 to 4 dotted numbers with an
    /// optional build part: a line id such as `8.5`, or any other folder
    /// name, is not a runtime version. Each number is plain ASCII digits
    /// with no sign and no leading zero, so one version has one spelling.
    pub fn parse(text: &str) -> Option<Self> {
        let (dotted, build) = match text.split_once('-') {
            Some((dotted, suffix)) => (dotted, Build::parse_suffix(suffix)?),
            None => (text, Build::None),
        };
        let numbers: Vec<u32> = dotted.split('.').map(number).collect::<Option<_>>()?;
        if !(3..=4).contains(&numbers.len()) {
            return None;
        }
        Some(Self { numbers, build })
    }

    /// The line the version belongs to: its first two numbers ("8.5").
    pub fn line(&self) -> String {
        let (major, minor) = self.major_minor();
        format!("{major}.{minor}")
    }

    /// The line as numbers, for sorting lines numerically.
    pub fn major_minor(&self) -> (u32, u32) {
        (self.numbers[0], self.numbers[1])
    }

    /// The upstream version without our build part: "8.5.13" for
    /// `8.5.13-ck2` or `8.5.13-20261227-01`.
    pub fn upstream(&self) -> String {
        self.numbers
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(".")
    }

    /// Whether `other` is the same upstream version, whatever its build.
    pub fn same_upstream(&self, other: &Self) -> bool {
        self.numbers == other.numbers
    }

    pub fn build(&self) -> Build {
        self.build
    }
}

fn all_digits(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_digit())
}

/// A canonical decimal number: ASCII digits only, and no leading zero
/// except `0` itself.
fn number(text: &str) -> Option<u32> {
    let canonical = !text.is_empty() && all_digits(text) && (text == "0" || !text.starts_with('0'));
    if !canonical {
        return None;
    }
    text.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> PatchVersion {
        PatchVersion::parse(text).unwrap_or_else(|| panic!("{text} should parse"))
    }

    #[test]
    fn versions_parse_refuse_and_order() {
        let cases = [
            ("8.5.13", vec![8, 5, 13], Build::None),
            ("8.5.13-ck1", vec![8, 5, 13], Build::Ck(1)),
            ("7.4.33-ck12", vec![7, 4, 33], Build::Ck(12)),
            // MySQL's four-part refresh shape, the same parse.
            ("8.4.13.1-ck1", vec![8, 4, 13, 1], Build::Ck(1)),
            ("8.0.0", vec![8, 0, 0], Build::None),
            ("1.30.10-ck10", vec![1, 30, 10], Build::Ck(10)),
            (
                "8.5.13-20261227-01",
                vec![8, 5, 13],
                Build::Dated {
                    date: 20_261_227,
                    number: 1,
                },
            ),
            (
                "8.4.13.1-20270131-99",
                vec![8, 4, 13, 1],
                Build::Dated {
                    date: 20_270_131,
                    number: 99,
                },
            ),
        ];
        for (text, numbers, build) in cases {
            assert_eq!(
                PatchVersion::parse(text),
                Some(PatchVersion { numbers, build }),
                "{text}"
            );
        }
        for other in [
            "8.5",
            "8",
            "8.5.13.1.2.1",
            "8.5.13-x1",
            "8.5.13-ck",
            "x.y.z",
            "",
            // One spelling per version: no sign, no leading zero, no
            // non-ASCII digit, and a ck build starts at 1.
            "+8.5.13",
            "8.+5.13",
            "8.5.13-ck+1",
            "8.05.13",
            "08.5.13",
            "8.5.013",
            "8.5.13-ck01",
            "8.5.13-ck0",
            "8.5.\u{0663}",
            "8..13",
            // The dated shape: exactly 8 date digits, month 01-12, day
            // 01-31, exactly 2 build digits from 01.
            "8.5.13-2026122-01",
            "8.5.13-202612270-01",
            "8.5.13-20261327-01",
            "8.5.13-20260027-01",
            "8.5.13-20261200-01",
            "8.5.13-20261232-01",
            "8.5.13-20261227-00",
            "8.5.13-20261227-1",
            "8.5.13-20261227-001",
            "8.5.13-20261227-+1",
            "8.5.13-+0261227-01",
            "8.5.13-20261227",
            "8.5.13-20261227-01-ck1",
            "8.5.13-ck1-20261227-01",
            "8.5.13-2026-12-27-01",
            "8.5-20261227-01",
        ] {
            assert_eq!(PatchVersion::parse(other), None, "{other}");
        }

        let version = parse("8.4.13.1-20261227-02");
        assert_eq!(version.line(), "8.4");
        assert_eq!(version.major_minor(), (8, 4));
        assert_eq!(version.upstream(), "8.4.13.1");
        assert!(version.same_upstream(&parse("8.4.13.1-ck3")));
        assert!(!version.same_upstream(&parse("8.4.13-ck3")));

        // Oldest to newest: upstream numbers first, then none < ck < dated,
        // dates before build numbers.
        let ordered = [
            "8.4.13",
            "8.4.13-ck1",
            "8.4.13-ck99",
            "8.4.13-00010101-01",
            "8.4.13-20261227-01",
            "8.4.13-20261227-99",
            "8.4.13-20261228-01",
            "8.4.13.1",
            "8.4.13.1-ck1",
            "8.4.14",
            "8.4.14-ck1",
        ];
        for pair in ordered.windows(2) {
            assert!(parse(pair[0]) < parse(pair[1]), "{} < {}", pair[0], pair[1]);
        }

        let label = |text: &str| parse(text).build().label();
        assert_eq!(label("8.5.13"), None);
        assert_eq!(label("8.5.13-ck2").as_deref(), Some("2"));
        assert_eq!(label("8.5.13-20261227-01").as_deref(), Some("2026-12-27"));
        assert_eq!(
            label("8.5.13-20261227-02").as_deref(),
            Some("2026-12-27 #2")
        );
    }
}
