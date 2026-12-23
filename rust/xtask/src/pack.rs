//! Packaging: lays out the application directory, archives it, and signs releases.
//!
//! Layout and file formats are documented in `docs/rust-refactor/05-data-compat.md` §7.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const CORE_BINARIES: [&str; 4] = ["mt-host", "mt-gateway", "mt-storaged", "mt-plugin-runner"];
/// The project license and the notices that dependencies ask for.
const LEGAL_FILES: [&str; 2] = ["LICENSE", "THIRD_PARTY_NOTICES.md"];
/// Frontend files that get a compressed copy, which the gateway sends instead. It sends
/// `index.html` from memory.
const COMPRESSED_TYPES: [&str; 6] = ["css", "js", "json", "mjs", "svg", "wasm"];
const MIN_COMPRESSED_BYTES: usize = 1024;
const BASE_API: u32 = 2;
/// What the Windows desktop version up to 1.0.15 shows instead of offering an installer.
const WINDOWS_REASON: &str = "从 1.2.00 起，服务器只在 Docker 里运行，这个自带服务器的 Windows 桌面版不再更新，可以继续使用。\
    想用新版，请先用 Docker 安装 MediaTree 服务器，再用浏览器打开。";
const PLATFORMS: [&str; 2] = ["linux-amd64", "linux-arm64"];

type Result<T> = std::result::Result<T, String>;

pub struct BundleInput {
    pub out: PathBuf,
    pub bin_dir: PathBuf,
    pub wasm_dir: PathBuf,
    pub frontend: PathBuf,
    pub platform: String,
}

/// Builds the application directory in `input.out` and returns its version.
pub fn bundle(root: &Path, input: &BundleInput) -> Result<String> {
    if !PLATFORMS.contains(&input.platform.as_str()) {
        return Err(format!("unsupported platform {}", input.platform));
    }
    if input.out.exists() {
        return Err(format!("{} already exists", input.out.display()));
    }
    let version = read(&root.join("VERSION"))?
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if version.is_empty() {
        return Err("VERSION is empty".into());
    }

    let out = &input.out;
    write(&out.join("VERSION"), format!("{version}\n").as_bytes())?;
    for name in LEGAL_FILES {
        copy(&root.join(name), &out.join(name))?;
    }
    for name in CORE_BINARIES {
        copy_program(&input.bin_dir.join(name), &out.join("bin").join(name))?;
    }
    for source in manifests(&root.join("rust/modules"), "module.json")? {
        bundle_module(&source, input, &version)?;
    }
    for source in manifests(&root.join("rust/plugins"), "plugin.json")? {
        let mut manifest = parse(&source)?;
        let id = text(&manifest, "id", &source)?;
        let entry = text(&manifest, "entry", &source)?;
        let dir = out.join("plugins").join(&id);
        manifest["version"] = json!(version);
        write_json(&dir.join("plugin.json"), &manifest)?;
        copy(&input.wasm_dir.join(&entry), &dir.join(&entry))?;
    }
    if !input.frontend.join("index.html").is_file() {
        return Err(format!("{} has no index.html", input.frontend.display()));
    }
    for file in files_below(&input.frontend)? {
        if file.extension().is_some_and(|ext| ext == "map") || is_dotfile(&file) {
            continue;
        }
        let target = out.join("frontend/dist").join(&file);
        copy(&input.frontend.join(&file), &target)?;
        compress_beside(&target)?;
    }

    let mut hashes = serde_json::Map::new();
    for file in files_below(out)? {
        let name = slash_path(&file)?;
        hashes.insert(name, json!(sha256_file(&out.join(&file))?));
    }
    write_json(
        &out.join("manifest.json"),
        &json!({
            "version": version,
            "base_api": BASE_API,
            "platform": input.platform,
            "files": hashes,
        }),
    )?;
    Ok(version)
}

fn bundle_module(source: &Path, input: &BundleInput, version: &str) -> Result<()> {
    let mut manifest = parse(source)?;
    let id = text(&manifest, "id", source)?;
    let entry = text(&manifest, "entry", source)?;
    let program = Path::new(&entry)
        .file_name()
        .ok_or_else(|| format!("{}: bad entry", source.display()))?;
    let dir = input.out.join("modules").join(&id);
    let target = dir.join(&entry);
    copy_program(&input.bin_dir.join(program), &target)?;
    manifest["version"] = json!(version);
    manifest["files"] = json!([{ "path": entry, "sha256": sha256_file(&target)? }]);
    write_json(&dir.join("module.json"), &manifest)
}

/// Writes `<file>.gz` next to a frontend file worth compressing. Same input, same bytes.
fn compress_beside(file: &Path) -> Result<()> {
    let extension = file.extension().and_then(|ext| ext.to_str());
    if !extension.is_some_and(|ext| COMPRESSED_TYPES.contains(&ext)) {
        return Ok(());
    }
    let data = fs::read(file).map_err(|e| io(file, &e))?;
    if data.len() <= MIN_COMPRESSED_BYTES {
        return Ok(());
    }
    let mut target = file.as_os_str().to_owned();
    target.push(".gz");
    let target = PathBuf::from(target);
    let mut gz = gzip(Vec::new());
    let packed = gz
        .write_all(&data)
        .and_then(|()| gz.finish())
        .map_err(|e| io(&target, &e))?;
    write(&target, &packed)
}

/// The strongest level, and no time in the header.
fn gzip<W: Write>(to: W) -> flate2::write::GzEncoder<W> {
    flate2::GzBuilder::new()
        .mtime(0)
        .write(to, flate2::Compression::best())
}

/// Writes `mediatree-app-<version>-<platform>.tar.gz`. Same input, same bytes.
pub fn archive(dir: &Path, out_dir: &Path) -> Result<PathBuf> {
    let manifest = parse(&dir.join("manifest.json"))?;
    let version = text(&manifest, "version", dir)?;
    let platform = text(&manifest, "platform", dir)?;
    fs::create_dir_all(out_dir).map_err(|e| io(out_dir, &e))?;
    let path = out_dir.join(format!("mediatree-app-{version}-{platform}.tar.gz"));
    let file = fs::File::create(&path).map_err(|e| io(&path, &e))?;
    let mut tar = tar::Builder::new(gzip(file));
    for name in files_below(dir)? {
        let full = dir.join(&name);
        let data = fs::read(&full).map_err(|e| io(&full, &e))?;
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(if is_program(&name) { 0o755 } else { 0o644 });
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        tar.append_data(&mut header, &name, data.as_slice())
            .map_err(|e| io(&full, &e))?;
    }
    tar.into_inner()
        .and_then(flate2::write::GzEncoder::finish)
        .and_then(|mut file| file.flush())
        .map_err(|e| io(&path, &e))?;
    Ok(path)
}

/// Writes the release manifest and `.sha256` for every archive of `version` in `dir`.
///
/// The top-level `archive` / `sha256` / `size` repeat the amd64 entry: the Python
/// updater reads those, sees `base_api: 2` and asks for a full image update.
pub fn release_manifest(
    dir: &Path,
    version: &str,
    requires_image: bool,
    reason: &str,
) -> Result<PathBuf> {
    let mut archives = serde_json::Map::new();
    let mut sums = String::new();
    for platform in PLATFORMS {
        let name = format!("mediatree-app-{version}-{platform}.tar.gz");
        let path = dir.join(&name);
        if !path.is_file() {
            continue;
        }
        let sha = sha256_file(&path)?;
        let size = fs::metadata(&path).map_err(|e| io(&path, &e))?.len();
        sums.push_str(&format!("{sha}  {name}\n"));
        archives.insert(
            platform.into(),
            json!({ "archive": name, "sha256": sha, "size": size }),
        );
    }
    let first = archives
        .get(PLATFORMS[0])
        .or_else(|| archives.values().next())
        .cloned()
        .ok_or_else(|| format!("no archive of {version} in {}", dir.display()))?;
    let path = dir.join(format!("mediatree-app-{version}.manifest.json"));
    write_json(
        &path,
        &json!({
            "version": version,
            "base_api": BASE_API,
            "requires_image_update": requires_image,
            "reason": reason,
            "requires_windows_base_update": true,
            "windows_reason": WINDOWS_REASON,
            "archive": first["archive"],
            "sha256": first["sha256"],
            "size": first["size"],
            "notes": "",
            "archives": archives,
        }),
    )?;
    write(
        &dir.join(format!("mediatree-app-{version}.sha256")),
        sums.as_bytes(),
    )?;
    Ok(path)
}

/// Creates `<key_id>.pk8` (private, mode 0600) and `<key_id>.pub` (hex, goes into the image).
pub fn keygen(out_dir: &Path, key_id: &str) -> Result<()> {
    let secret = out_dir.join(format!("{key_id}.pk8"));
    if secret.exists() {
        return Err(format!("{} already exists", secret.display()));
    }
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
        .map_err(|_| "cannot generate a key".to_string())?;
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).map_err(|e| e.to_string())?;
    fs::create_dir_all(out_dir).map_err(|e| io(out_dir, &e))?;
    write_private(&secret, pkcs8.as_ref())?;
    let public = hex(pair.public_key().as_ref());
    write(
        &out_dir.join(format!("{key_id}.pub")),
        format!("{public}\n").as_bytes(),
    )
}

/// Writes `<manifest>.sig`: `<key_id> <base64 ed25519 signature of the file's bytes>`.
pub fn sign(manifest: &Path, key: &Path) -> Result<PathBuf> {
    let key_id = key
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or("the key file needs a name")?;
    let secret = fs::read(key).map_err(|e| io(key, &e))?;
    let pair = Ed25519KeyPair::from_pkcs8(&secret).map_err(|e| format!("bad key: {e}"))?;
    let data = fs::read(manifest).map_err(|e| io(manifest, &e))?;
    let signature = base64::engine::general_purpose::STANDARD.encode(pair.sign(&data));
    let mut path = manifest.as_os_str().to_owned();
    path.push(".sig");
    let path = PathBuf::from(path);
    write(&path, format!("{key_id} {signature}\n").as_bytes())?;
    Ok(path)
}

/// `<dir>/<name>/<file>` for every direct child that has one, sorted.
fn manifests(dir: &Path, file: &str) -> Result<Vec<PathBuf>> {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| io(dir, &e))?
        .filter_map(|entry| Some(entry.ok()?.path().join(file)))
        .filter(|path| path.is_file())
        .collect();
    found.sort();
    Ok(found)
}

/// Every regular file below `dir`, relative and sorted. Links are refused.
fn files_below(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let current = dir.join(&relative);
        for entry in fs::read_dir(&current).map_err(|e| io(&current, &e))? {
            let entry = entry.map_err(|e| io(&current, &e))?;
            let name = relative.join(entry.file_name());
            let kind = entry.file_type().map_err(|e| io(&entry.path(), &e))?;
            if kind.is_dir() {
                pending.push(name);
            } else if kind.is_file() {
                found.push(name);
            } else {
                return Err(format!("{} is not a regular file", entry.path().display()));
            }
        }
    }
    found.sort();
    Ok(found)
}

fn is_program(name: &Path) -> bool {
    name.parent().is_some_and(|dir| dir.ends_with("bin"))
}

fn is_dotfile(name: &Path) -> bool {
    name.file_name()
        .is_some_and(|file| file.to_string_lossy().starts_with('.'))
}

fn slash_path(path: &Path) -> Result<String> {
    path.to_str()
        .map(|text| text.replace('\\', "/"))
        .ok_or_else(|| format!("{} is not UTF-8", path.display()))
}

fn sha256_file(path: &Path) -> Result<String> {
    let data = fs::read(path).map_err(|e| io(path, &e))?;
    Ok(hex(&Sha256::digest(data)))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|e| io(path, &e))
}

fn parse(path: &Path) -> Result<Value> {
    serde_json::from_str(&read(path)?).map_err(|e| format!("{}: {e}", path.display()))
}

fn text(value: &Value, key: &str, source: &Path) -> Result<String> {
    value[key]
        .as_str()
        .filter(|text| !text.is_empty() && !text.contains(".."))
        .map(str::to_string)
        .ok_or_else(|| format!("{}: missing or bad `{key}`", source.display()))
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| io(parent, &e))?;
    }
    fs::write(path, data).map_err(|e| io(path, &e))
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    let mut data = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    data.push(b'\n');
    write(path, &data)
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(path)
        .and_then(|mut file| file.write_all(data))
        .map_err(|e| io(path, &e))
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| io(parent, &e))?;
    }
    fs::copy(from, to).map_err(|e| io(from, &e))?;
    set_mode(to, 0o644)
}

fn copy_program(from: &Path, to: &Path) -> Result<()> {
    copy(from, to)?;
    set_mode(to, 0o755)
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|e| io(path, &e))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

fn io(path: &Path, error: &std::io::Error) -> String {
    format!("{}: {error}", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{UnparsedPublicKey, ED25519};

    /// A repository with one module, one plugin and fake build output.
    fn fixture(dir: &Path) -> BundleInput {
        let put = |name: &str, data: &str| write(&dir.join(name), data.as_bytes()).unwrap();
        put("VERSION", "1.2.03\n");
        for name in LEGAL_FILES {
            put(name, name);
        }
        for name in CORE_BINARIES.iter().chain(&["mod-scan"]) {
            put(&format!("target/{name}"), name);
        }
        put(
            "rust/modules/scan/module.json",
            r#"{"id":"scan","entry":"bin/mod-scan","version":"0.0.0"}"#,
        );
        put(
            "rust/plugins/tmdb/plugin.json",
            r#"{"id":"tmdb","entry":"plugin_tmdb.wasm","version":"0.0.0"}"#,
        );
        put("rust/plugins/wit/scraper.wit", "");
        put("wasm/plugin_tmdb.wasm", "wasm");
        put("dist/index.html", "<html>");
        put("dist/assets/app.js.map", "{}");
        BundleInput {
            out: dir.join("app"),
            bin_dir: dir.join("target"),
            wasm_dir: dir.join("wasm"),
            frontend: dir.join("dist"),
            platform: "linux-amd64".into(),
        }
    }

    #[test]
    fn a_bundle_has_the_documented_layout_and_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let input = fixture(dir.path());
        assert_eq!(bundle(dir.path(), &input).unwrap(), "1.2.03");
        let files: Vec<String> = files_below(&input.out)
            .unwrap()
            .iter()
            .map(|file| slash_path(file).unwrap())
            .collect();
        assert_eq!(
            files,
            [
                "LICENSE",
                "THIRD_PARTY_NOTICES.md",
                "VERSION",
                "bin/mt-gateway",
                "bin/mt-host",
                "bin/mt-plugin-runner",
                "bin/mt-storaged",
                "frontend/dist/index.html",
                "manifest.json",
                "modules/scan/bin/mod-scan",
                "modules/scan/module.json",
                "plugins/tmdb/plugin.json",
                "plugins/tmdb/plugin_tmdb.wasm",
            ]
        );
        let module = parse(&input.out.join("modules/scan/module.json")).unwrap();
        assert_eq!(module["version"], "1.2.03");
        assert_eq!(
            module["files"][0]["sha256"],
            hex(&Sha256::digest(b"mod-scan"))
        );
        assert!(bundle(dir.path(), &input).is_err(), "never overwrites");
    }

    #[test]
    fn large_frontend_text_gets_a_compressed_copy() {
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        let mut input = fixture(dir.path());
        let script: String = (0..500).map(|line| format!("call({line});\n")).collect();
        for (name, data) in [
            ("modules/home/1-a/index.js", script.as_str()),
            ("assets/limit.css", &script[..1024]),
            ("assets/over.css", &script[..1025]),
            ("fonts/cjk.woff2", &script),
            ("index.html", &script),
        ] {
            write(&input.frontend.join(name), data.as_bytes()).unwrap();
        }
        let mut copies = Vec::new();
        for out in ["first", "second"] {
            input.out = dir.path().join(out);
            bundle(dir.path(), &input).unwrap();
            let manifest = parse(&input.out.join("manifest.json")).unwrap();
            let files = manifest["files"].as_object().unwrap();
            let listed: Vec<&String> = files.keys().filter(|name| name.ends_with(".gz")).collect();
            let script = "frontend/dist/modules/home/1-a/index.js.gz";
            assert_eq!(listed, ["frontend/dist/assets/over.css.gz", script]);
            let copy = fs::read(input.out.join(script)).unwrap();
            assert_eq!(files[script], hex(&Sha256::digest(&copy)));
            copies.push(copy);
        }
        assert_eq!(copies[0], copies[1]);
        assert_eq!(copies[0][4..8], [0; 4], "no time");
        let mut text = String::new();
        flate2::read::GzDecoder::new(copies[0].as_slice())
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, script);
    }

    #[test]
    fn archives_are_reproducible_and_listed_per_platform() {
        let dir = tempfile::tempdir().unwrap();
        let input = fixture(dir.path());
        bundle(dir.path(), &input).unwrap();
        let first = fs::read(archive(&input.out, &dir.path().join("a")).unwrap()).unwrap();
        let second = fs::read(archive(&input.out, &dir.path().join("b")).unwrap()).unwrap();
        assert_eq!(first, second);

        let path = release_manifest(&dir.path().join("a"), "1.2.03", true, "原因").unwrap();
        let manifest = parse(&path).unwrap();
        assert_eq!(manifest["base_api"], 2);
        assert_eq!(manifest["requires_windows_base_update"], true);
        assert_eq!(
            manifest["archives"]["linux-amd64"]["sha256"],
            hex(&Sha256::digest(&first))
        );
        assert_eq!(
            manifest["sha256"],
            manifest["archives"]["linux-amd64"]["sha256"]
        );
        assert!(manifest["archives"]["linux-arm64"].is_null());
    }

    #[test]
    fn a_signature_verifies_with_the_published_key() {
        let dir = tempfile::tempdir().unwrap();
        keygen(dir.path(), "release-1").unwrap();
        assert!(keygen(dir.path(), "release-1").is_err(), "never overwrites");
        let manifest = dir.path().join("m.json");
        write(&manifest, b"{}").unwrap();
        let line = read(&sign(&manifest, &dir.path().join("release-1.pk8")).unwrap()).unwrap();
        let (key_id, signature) = line.trim().split_once(' ').unwrap();
        assert_eq!(key_id, "release-1");
        let public: Vec<u8> = read(&dir.path().join("release-1.pub"))
            .unwrap()
            .trim()
            .as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect();
        let signature = base64::engine::general_purpose::STANDARD
            .decode(signature)
            .unwrap();
        UnparsedPublicKey::new(&ED25519, public)
            .verify(b"{}", &signature)
            .unwrap();
    }
}
