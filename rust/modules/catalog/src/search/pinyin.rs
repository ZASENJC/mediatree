use std::collections::HashMap;

use pinyin::ToPinyinMulti;

/// 更短的首字母几乎能匹配任何标题。
const MIN_LETTERS: usize = 2;
const MAX_LETTERS: usize = 64;

/// 标题里参与匹配的字符：汉字，以及小写的 ASCII 字母和数字。其他字符被忽略。
#[derive(Debug)]
struct Symbol {
    /// 汉字的全部读音，`ü` 写作 `v`；字母和数字就是它自己。
    readings: Vec<String>,
    han: bool,
}

/// 出现过的字符。标题只存编号，一万部影片也只占几兆内存。
#[derive(Debug, Default)]
pub struct Alphabet {
    symbols: Vec<Symbol>,
    ids: HashMap<char, Option<u16>>,
}

/// 编码后的标题。
#[derive(Debug, PartialEq, Eq)]
pub struct Spelling(Box<[u16]>);

/// 能当作拼音的搜索词。
#[derive(Debug, PartialEq, Eq)]
pub struct Query(String);

impl Query {
    /// 只接受字母和数字，至少两位并且含字母；空格和隔音符号被去掉。
    pub fn parse(raw: &str) -> Option<Self> {
        let mut text = String::new();
        for character in raw.chars() {
            match character {
                ' ' | '\'' | '’' => {}
                'ü' | 'Ü' => text.push('v'),
                _ if character.is_ascii_alphanumeric() => {
                    text.push(character.to_ascii_lowercase());
                }
                _ => return None,
            }
        }
        let usable = (MIN_LETTERS..=MAX_LETTERS).contains(&text.len())
            && text.contains(|character: char| character.is_ascii_alphabetic());
        usable.then_some(Self(text))
    }
}

impl Alphabet {
    /// 编码一个标题；没有汉字时返回 `None`，这样的标题只走原有搜索。
    pub fn spell(&mut self, title: &str) -> Option<Spelling> {
        let symbols: Box<[u16]> = title
            .chars()
            .filter_map(|character| self.symbol(character))
            .collect();
        let has_han = symbols.iter().any(|id| self.symbols[usize::from(*id)].han);
        has_han.then_some(Spelling(symbols))
    }

    fn symbol(&mut self, character: char) -> Option<u16> {
        if let Some(known) = self.ids.get(&character) {
            return *known;
        }
        let id = read(character).and_then(|symbol| {
            let id = u16::try_from(self.symbols.len()).ok()?;
            self.symbols.push(symbol);
            Some(id)
        });
        self.ids.insert(character, id);
        id
    }

    /// 从标题的某个字开始，搜索词是连续几个字的全拼（最后一个字可以没打完）或首字母。
    ///
    /// 多音字任一读音即可。至少要用到一个汉字，否则与原有搜索重复。
    pub fn matches(&self, title: &Spelling, query: &Query) -> bool {
        (0..title.0.len()).any(|start| {
            let rest = &title.0[start..];
            self.initials(rest, &query.0) || self.full(rest, &query.0, false)
        })
    }

    fn initials(&self, title: &[u16], query: &str) -> bool {
        let Some(title) = title.get(..query.len()) else {
            return false;
        };
        let mut han = false;
        let matched = title.iter().zip(query.bytes()).all(|(id, letter)| {
            let symbol = &self.symbols[usize::from(*id)];
            han |= symbol.han;
            let mut readings = symbol.readings.iter();
            readings.any(|reading| reading.as_bytes().first() == Some(&letter))
        });
        matched && han
    }

    fn full(&self, title: &[u16], query: &str, han: bool) -> bool {
        if query.is_empty() {
            return han;
        }
        let Some((id, rest)) = title.split_first() else {
            return false;
        };
        let symbol = &self.symbols[usize::from(*id)];
        let han = han || symbol.han;
        symbol
            .readings
            .iter()
            .any(|reading| match query.strip_prefix(reading.as_str()) {
                Some(query) => self.full(rest, query, han),
                None => han && reading.starts_with(query),
            })
    }
}

fn read(character: char) -> Option<Symbol> {
    if character.is_ascii_alphanumeric() {
        return Some(Symbol {
            readings: vec![character.to_ascii_lowercase().to_string()],
            han: false,
        });
    }
    let mut readings: Vec<String> = character
        .to_pinyin_multi()?
        .into_iter()
        .map(|reading| reading.plain().replace('ü', "v"))
        .collect();
    readings.sort();
    readings.dedup();
    Some(Symbol {
        readings,
        han: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(title: &str, query: &str) -> bool {
        let mut alphabet = Alphabet::default();
        let Some(title) = alphabet.spell(title) else {
            return false;
        };
        Query::parse(query).is_some_and(|query| alphabet.matches(&title, &query))
    }

    #[test]
    fn full_spelling_and_initials_match_from_any_character() {
        let title = "葬送的芙莉莲";
        for query in [
            "zangsong",
            "Zang Song",
            "zangsongdefulilian",
            "zangso",
            "fulilian",
            "zsdfll",
            "ZSDFLL",
            "fll",
        ] {
            assert!(matches(title, query), "{query}");
        }
        for query in [
            "zslfll",
            "angsong",
            "zsong",
            "zangsonglian",
            "frieren",
            "z",
            "11",
        ] {
            assert!(!matches(title, query), "{query}");
        }
    }

    #[test]
    fn any_reading_of_a_character_is_enough() {
        for (title, queries) in [
            ("重生", ["chongsheng", "zhongsheng", "cs"]),
            ("行尸走肉", ["xingshi", "hangshi", "xszr"]),
            ("音乐之声", ["yinyue", "yinle", "yyzs"]),
            ("长安", ["changan", "zhangan", "chang'an"]),
            ("女儿国", ["nverguo", "nüer", "neg"]),
        ] {
            for query in queries {
                assert!(matches(title, query), "{title} {query}");
            }
        }
    }

    #[test]
    fn letters_and_digits_count_only_next_to_a_character() {
        assert!(matches("流浪地球 2", "liulangdiqiu2"));
        assert!(matches("流浪地球 2", "lldq2"));
        assert!(matches("沙丘 Dune", "shaqiudune"));
        assert!(!matches("沙丘 Dune Part", "dunepart"));
        assert!(!matches("Sousou no Frieren", "nofrieren"));
        assert!(matches("葬送のフリーレン", "zangsong"));
    }

    #[test]
    fn other_search_terms_are_not_pinyin() {
        for query in ["", " ", "a", "2012", "葬送", "a-b", "%"] {
            assert_eq!(Query::parse(query), None, "{query}");
        }
    }
}
