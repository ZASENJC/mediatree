//! 发布清单的 ed25519 签名。格式见 `docs/rust-refactor/05-data-compat.md` §7。

use std::collections::HashMap;
use std::io;
use std::path::Path;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ring::signature::{UnparsedPublicKey, ED25519};

use crate::refusal::Refusal;

/// 镜像里内置的公钥，按密钥名索引。
#[derive(Debug, Default)]
pub struct Keys(HashMap<String, Vec<u8>>);

impl Keys {
    /// 目录不存在等于没有公钥；读不出来的公钥必须报错，否则会悄悄变成不核对。
    pub fn load(directory: &Path) -> io::Result<Self> {
        let entries = match std::fs::read_dir(directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            entries => entries?,
        };
        let mut keys = HashMap::new();
        for entry in entries {
            let path = entry?.path();
            let name = path.file_stem().and_then(|name| name.to_str());
            if let (Some(name), true) = (name, path.extension().is_some_and(|it| it == "pub")) {
                let key = unhex(std::fs::read_to_string(&path)?.trim())
                    .ok_or_else(|| io::Error::other(format!("{} is malformed", path.display())))?;
                keys.insert(name.to_owned(), key);
            }
        }
        Ok(Self(keys))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `signature` 是 `<密钥名> <base64>`。
    pub fn verify(&self, manifest: &[u8], signature: &str) -> Result<(), Refusal> {
        let refuse = |message: &str| Refusal::new(500, message);
        let malformed = || refuse("应用包签名格式不对，已停止更新。");
        let (name, encoded) = signature.trim().split_once(' ').ok_or_else(malformed)?;
        let bytes = STANDARD.decode(encoded.trim()).map_err(|_| malformed())?;
        let key = self.0.get(name).ok_or_else(|| {
            refuse("应用包使用了未知的签名密钥，已停止更新。请使用完整镜像更新。")
        })?;
        UnparsedPublicKey::new(&ED25519, key)
            .verify(manifest, &bytes)
            .map_err(|_| refuse("应用包签名核对失败，已停止更新。"))
    }
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let pairs = (0..text.len()).step_by(2);
    pairs
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}
