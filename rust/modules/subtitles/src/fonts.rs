use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use bytes::Bytes;
use mt_fs::{write_atomic_with, PathError, Root};
use mt_naming::py::{lower_suffix, path_stem};
use regex::Regex;
use serde::Serialize;
use tokio::sync::mpsc::Receiver;

use crate::family;

const FONT_TYPES: [(&str, &str); 5] = [
    (".ttf", "font/ttf"),
    (".otf", "font/otf"),
    (".ttc", "font/collection"),
    (".woff", "font/woff"),
    (".woff2", "font/woff2"),
];
const SYSTEM_ROOTS: [&str; 5] = [
    "/usr/share/fonts/opentype/noto",
    "/usr/share/fonts/truetype/noto",
    "/usr/share/fonts/truetype/wqy",
    "/System/Library/Fonts",
    "/Library/Fonts",
];
const MAX_SYSTEM_FONTS: usize = 32;
const PREFERRED: [&str; 7] = [
    "sourcehansanscn-bold.woff2",
    "sourcehansanscn-regular.woff2",
    "notosanscjk-regular.ttc",
    "notosanscjk-bold.ttc",
    "notoserifcjk-regular.ttc",
    "notoserifcjk-bold.ttc",
    "wqy-microhei.ttc",
];

/// 能显示中日韩文字的字体，按文件名或族名辨认。
static CJK: LazyLock<Regex> = LazyLock::new(|| {
    let pattern = r"(?i)source\s*han|noto\s*sans\s*cjk|noto\s*serif\s*cjk|noto.*cjk|wenquanyi|wqy|pingfang|hiragino|yu\s*gothic|meiryo|simhei|simsun|yahei|microsoft\s*yahei|songti|heiti|思源|宋体|黑体|微软雅黑|蘋方|苹方|ヒラギノ|游ゴシック|メイリオ";
    Regex::new(pattern).expect("a valid built-in pattern")
});

/// 扩展名不是字体时为 `None`。
pub(crate) fn content_type(name: &str) -> Option<&'static str> {
    let suffix = lower_suffix(name);
    let known = FONT_TYPES.iter().find(|(ext, _)| *ext == suffix);
    known.map(|(_, content_type)| *content_type)
}

/// 字体列表的一项，字段顺序与 Python 相同。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Listed {
    pub(crate) name: String,
    pub(crate) size: u64,
    pub(crate) family: String,
    pub(crate) source: &'static str,
    pub(crate) default: bool,
}

/// 数据目录里上传的字体，和系统自带的中日韩字体。
pub(crate) struct Fonts {
    dir: PathBuf,
    system_roots: Vec<PathBuf>,
    /// 镜像里的字体在运行期间不变，只找一次。
    system: OnceLock<Vec<PathBuf>>,
}

impl Fonts {
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("fonts"),
            system_roots: SYSTEM_ROOTS.map(PathBuf::from).to_vec(),
            system: OnceLock::new(),
        }
    }

    pub(crate) fn list(&self) -> Vec<Listed> {
        let mut fonts = self.uploaded();
        for path in self.system() {
            let Ok(file) = File::open(path) else {
                continue;
            };
            let name = format!("system/{}", file_name(path));
            fonts.extend(listed(name, "system", file));
        }
        if let Some(default) = default_index(&fonts) {
            fonts[default].default = true;
        }
        fonts
    }

    /// 播放器没有指定字体时使用的一份，返回文件与类型。
    pub(crate) fn open_default(&self) -> Option<(File, &'static str)> {
        let uploaded = self.uploaded();
        match default_index(&uploaded) {
            Some(index) => self.open(&uploaded[index].name),
            None => {
                let path = self.system().first()?;
                Some((File::open(path).ok()?, content_type(file_name(path))?))
            }
        }
    }

    /// `system/<文件名>` 是系统字体，其余只看最后一段文件名。
    pub(crate) fn open(&self, name: &str) -> Option<(File, &'static str)> {
        let content_type = content_type(name)?;
        let base = name.rsplit('/').next()?;
        let file = if name.starts_with("system/") {
            let fonts = self.system();
            File::open(fonts.iter().find(|path| file_name(path) == base)?).ok()?
        } else {
            let font = Root::new(&self.dir).ok()?.resolve_existing(base).ok()?;
            font.open().ok()?
        };
        Some((file, content_type))
    }

    /// 写入上传的字体，同名覆盖（DIFF-016）。`None` 表示内容完整；
    /// 发送端没有给出它就关闭时，已写的部分会丢弃。
    pub(crate) fn save(
        &self,
        name: &str,
        mut chunks: Receiver<Option<Bytes>>,
    ) -> Result<String, PathError> {
        fs::create_dir_all(&self.dir)?;
        let target = Root::new(&self.dir)?.resolve_for_create(name)?;
        write_atomic_with(&target, 0o644, |file| loop {
            match chunks.blocking_recv() {
                Some(Some(chunk)) => file.write_all(&chunk)?,
                Some(None) => return Ok(()),
                None => return Err(io::ErrorKind::UnexpectedEof.into()),
            }
        })?;
        Ok(family_of(name, &mut target.open()?))
    }

    /// 是否存在并已删除。`name` 必须是一段文件名；是链接时只删链接。
    pub(crate) fn remove(&self, name: &str) -> io::Result<bool> {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
            return Ok(false);
        }
        match fs::remove_file(self.dir.join(name)) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// 按文件名排序；还没有上传过字体时目录不存在。
    fn uploaded(&self) -> Vec<Listed> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let names = entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok());
        let mut names: Vec<_> = names.filter(|name| content_type(name).is_some()).collect();
        names.sort();
        let fonts = names.into_iter().filter_map(|name| {
            let (file, _) = self.open(&name)?;
            listed(name, "uploaded", file)
        });
        fonts.collect()
    }

    fn system(&self) -> &[PathBuf] {
        self.system.get_or_init(|| {
            let mut found = Vec::new();
            for root in &self.system_roots {
                collect(root, &mut found);
            }
            found.sort_by_cached_key(|path| rank(file_name(path)));
            found.truncate(MAX_SYSTEM_FONTS);
            found
        })
    }
}

/// 上传的中日韩字体优先，其次是排在最前的系统字体。
fn default_index(fonts: &[Listed]) -> Option<usize> {
    let uploaded = fonts.iter().enumerate().filter(|(_, font)| {
        font.source == "uploaded" && (CJK.is_match(&font.name) || CJK.is_match(&font.family))
    });
    let best = uploaded.min_by_key(|(_, font)| rank(&font.name));
    best.map(|(index, _)| index)
        .or_else(|| fonts.iter().position(|font| font.source == "system"))
}

fn listed(name: String, source: &'static str, mut file: File) -> Option<Listed> {
    Some(Listed {
        size: file.metadata().ok()?.len(),
        family: family_of(name.rsplit('/').next()?, &mut file),
        name,
        source,
        default: false,
    })
}

fn family_of(name: &str, file: &mut File) -> String {
    family::read(file).unwrap_or_else(|| path_stem(name).to_owned())
}

fn file_name(path: &Path) -> &str {
    let name = path.file_name().and_then(|name| name.to_str());
    name.unwrap_or_default()
}

/// 不跟随指向目录的链接，与 Python 的 `rglob` 相同。
fn collect(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            collect(&path, found);
        } else if content_type(file_name(&path)).is_some()
            && CJK.is_match(file_name(&path))
            && path.is_file()
        {
            found.push(path);
        }
    }
}

/// 越小越适合作默认字体。
fn rank(name: &str) -> (usize, String) {
    let name = name.to_lowercase();
    let has = |part: &str| name.contains(part);
    let rank = match PREFERRED.iter().position(|preferred| *preferred == name) {
        Some(index) => index,
        None if has("notosanscjk") && has("regular") => 20,
        None if has("sourcehansans") => 30,
        None if has("wqy") || has("wenquanyi") => 40,
        None if has("pingfang") || has("hiragino") || has("meiryo") => 50,
        None if has("notoserifcjk") => 60,
        None => 100,
    };
    (rank, name)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sample(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    }

    fn fonts(data: &Path) -> Fonts {
        Fonts {
            system_roots: vec![data.join("system"), data.join("missing")],
            ..Fonts::new(data)
        }
    }

    fn names(fonts: &Fonts) -> Vec<(String, bool)> {
        let listed = fonts.list().into_iter();
        listed.map(|font| (font.name, font.default)).collect()
    }

    fn golden(name: &str) -> serde_json::Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../fixtures/golden/playback_subtitles")
            .join(name);
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn rules_match_the_golden() {
        let constants = golden("constants.json")["subtitles"].take();
        assert_eq!(constants["system_font_roots"], json!(SYSTEM_ROOTS));
        assert_eq!(constants["system_font_cap"], MAX_SYSTEM_FONTS);
        let preferred = constants["SYSTEM_FONT_PRIORITY"].as_array().unwrap().iter();
        let preferred = preferred.map(|name| name.as_str().unwrap().to_lowercase());
        assert_eq!(preferred.collect::<Vec<_>>(), PREFERRED);
        let pattern = constants["CJK_FONT_RE"].as_str().unwrap();
        assert_eq!(format!("({})", &CJK.as_str()["(?i)".len()..]), pattern);
        let mut suffixes = FONT_TYPES.map(|(suffix, _)| suffix);
        suffixes.sort_unstable();
        assert_eq!(constants["FONT_EXTS_sorted"], json!(suffixes));
    }

    #[test]
    fn listing_and_lookup_match_the_golden() {
        let golden = golden("font_management.json");
        let data = tempfile::tempdir().unwrap();
        let (system, uploaded) = (data.path().join("system"), data.path().join("fonts"));
        fs::create_dir(&system).unwrap();
        fs::create_dir(&uploaded).unwrap();
        for entry in golden["system_fonts"]["entries"].as_array().unwrap() {
            let name = entry["name"].as_str().unwrap();
            assert_eq!(json!(rank(name)), entry["rank"]);
            fs::write(system.join(name), "x").unwrap();
        }
        let fonts = fonts(data.path());
        let expected = golden["list_fonts"].as_array().unwrap().iter();
        let expected = expected.map(|font| {
            let name = font["name"].as_str().unwrap().to_owned();
            (name, font["default"] == true)
        });
        assert_eq!(names(&fonts), expected.collect::<Vec<_>>());
        assert!(fonts.list().iter().all(|font| font.source == "system"));

        for row in golden["resolve_font_path"].as_array().unwrap() {
            let name = row["name"].as_str().unwrap();
            // DIFF-048：Python 解析到目录的名字当作找不到。
            let found = row["exists"] == true && row["is_dir"] == false;
            assert_eq!(fonts.open(name).is_some(), found, "{name}");
            if row["exists"] == false {
                // 只看最后一段文件名。
                let target = uploaded.join(row["basename_only"].as_str().unwrap());
                fs::write(&target, name).unwrap();
                let (file, _) = fonts.open(name).unwrap();
                assert_eq!(io::read_to_string(file).unwrap(), name);
                fs::remove_file(target).unwrap();
            }
        }

        // 读不出族名时用文件名。
        for case in ["original_name_case", "temp_name_case"] {
            let case = &golden["upload"][case];
            let name = case["installed_name"].as_str().unwrap();
            fs::write(uploaded.join(name), "not a font").unwrap();
            let listed = fonts.list().into_iter().find(|font| font.name == name);
            assert_eq!(json!(listed.unwrap().family), case["family"]);
            assert!(fonts.remove(name).unwrap());
        }
    }

    #[test]
    fn system_fonts_are_filtered_ranked_and_capped() {
        let data = tempfile::tempdir().unwrap();
        let system = data.path().join("system");
        fs::create_dir_all(system.join("nested")).unwrap();
        std::os::unix::fs::symlink(&system, system.join("nested/loop")).unwrap();
        for name in [
            "nested/WenQuanYi.ttf",
            "NotoSerifCJK-Medium.ttc",
            "NotoSansCJK-Regular.ttc",
            "NotoSansCJKsc-Regular.otf",
            "wqy-microhei.ttc",
            "Songti.ttc",
            "DejaVuSans.ttf",
            "NotoSansCJK-Regular.txt",
        ] {
            fs::copy(sample("typographic.ttf"), system.join(name)).unwrap();
        }
        let found = fonts(data.path());
        let expected = [
            ("system/NotoSansCJK-Regular.ttc", true),
            ("system/wqy-microhei.ttc", false),
            ("system/NotoSansCJKsc-Regular.otf", false),
            ("system/WenQuanYi.ttf", false),
            ("system/NotoSerifCJK-Medium.ttc", false),
            ("system/Songti.ttc", false),
        ];
        assert_eq!(
            names(&found),
            expected.map(|(name, on)| (name.to_owned(), on))
        );
        assert_eq!(found.open_default().unwrap().1, "font/collection");
        assert!(found.open("system/WenQuanYi.ttf").is_some());
        assert!(found.open("system/any/WenQuanYi.ttf").is_some());
        for missing in ["system/DejaVuSans.ttf", "system/", "WenQuanYi.ttf"] {
            assert!(found.open(missing).is_none(), "{missing}");
        }

        for index in 0..40 {
            fs::write(system.join(format!("SimSun-{index}.ttf")), "x").unwrap();
        }
        assert_eq!(fonts(data.path()).list().len(), MAX_SYSTEM_FONTS);
    }

    // DIFF-112
    #[test]
    fn an_uploaded_cjk_font_becomes_the_default() {
        let data = tempfile::tempdir().unwrap();
        let system = data.path().join("system");
        let uploaded = data.path().join("fonts");
        fs::create_dir_all(&system).unwrap();
        fs::copy(
            sample("typographic.ttf"),
            system.join("NotoSansCJK-Bold.ttc"),
        )
        .unwrap();
        let fonts = fonts(data.path());
        assert_eq!(
            names(&fonts),
            [("system/NotoSansCJK-Bold.ttc".to_owned(), true)]
        );

        fs::create_dir(&uploaded).unwrap();
        fs::copy(sample("typographic.ttf"), uploaded.join("a.ttf")).unwrap();
        fs::write(uploaded.join("notes.txt"), "x").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", uploaded.join("b.ttf")).unwrap();
        let default = |fonts: &Fonts| {
            let listed = fonts.list().into_iter();
            listed
                .filter(|font| font.default)
                .map(|font| font.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&fonts).len(), 2);
        assert_eq!(default(&fonts), ["system/NotoSansCJK-Bold.ttc"]);
        // 按族名认出：示例黑体。
        fs::copy(sample("chinese.ttf"), uploaded.join("c.ttf")).unwrap();
        assert_eq!(default(&fonts), ["c.ttf"]);
        assert_eq!(fonts.open_default().unwrap().1, "font/ttf");
    }

    #[test]
    fn only_plain_names_can_be_removed() {
        let data = tempfile::tempdir().unwrap();
        let fonts = fonts(data.path());
        assert!(!fonts.remove("a.ttf").unwrap());
        fs::create_dir(data.path().join("fonts")).unwrap();
        fs::write(data.path().join("keep.ttf"), "x").unwrap();
        std::os::unix::fs::symlink("../keep.ttf", data.path().join("fonts/link.ttf")).unwrap();
        for name in ["", ".", "..", "../keep.ttf", "x/link.ttf", "a\0.ttf"] {
            assert!(!fonts.remove(name).unwrap(), "{name:?}");
        }
        assert!(fonts.remove("link.ttf").unwrap());
        assert!(data.path().join("keep.ttf").exists());
    }
}
