//! 完整备份：结构与 Python 的归档相同，只多出 `removed/`，Python 恢复时会忽略它。

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use bytes::Bytes;
use flate2::write::GzEncoder;
use flate2::Compression;
use futures_util::Stream;
use mt_store::removed::FOLDER;
use tar::{Builder, EntryType, Header};
use tokio::sync::mpsc;

use crate::snapshot::Snapshot;
use crate::staging::Staging;

const CHUNK: usize = 64 * 1024;
/// 排队等待发送的块数。客户端读得慢时打包会停下来等它。
const QUEUE: usize = 4;

/// 边打包边输出。打包失败时流以错误结束，客户端看到的是中断而不是残缺的归档。
///
/// `removed` 里是清理存档的副本，发完即删。
pub fn stream(
    snapshot: Snapshot,
    removed: Staging,
    data: PathBuf,
) -> impl Stream<Item = io::Result<Bytes>> {
    let (sender, receiver) = mpsc::channel(QUEUE);
    tokio::task::spawn_blocking(move || {
        let output = BufWriter::with_capacity(CHUNK, Chunks(sender.clone()));
        if let Err(error) = write(output, snapshot.path(), &data, &removed.contents()) {
            if error.kind() == io::ErrorKind::BrokenPipe {
                tracing::info!("the client stopped downloading a full backup");
            } else {
                tracing::error!(%error, "a full backup failed");
            }
            let _ = sender.blocking_send(Err(error));
        }
    });
    futures_util::stream::unfold(receiver, |mut receiver| async {
        receiver.recv().await.map(|chunk| (chunk, receiver))
    })
}

struct Chunks(mpsc::Sender<io::Result<Bytes>>);

impl Write for Chunks {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0
            .blocking_send(Ok(Bytes::copy_from_slice(data)))
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write(output: impl Write, database: &Path, data: &Path, removed: &Path) -> io::Result<()> {
    let mut archive = Builder::new(GzEncoder::new(output, Compression::default()));
    append_file(&mut archive, database, Path::new("browser.db"))?;
    for (parent, name) in [(data, "covers"), (data, "stills"), (removed, FOLDER)] {
        let directory = parent.join(name);
        if directory.is_dir() {
            append_directory(&mut archive, &directory, Path::new(name))?;
        }
    }
    archive.into_inner()?.finish()?.flush()
}

fn append_directory(
    archive: &mut Builder<impl Write>,
    directory: &Path,
    name: &Path,
) -> io::Result<()> {
    let mut header = Header::new_gnu();
    header.set_metadata(&fs::metadata(directory)?);
    header.set_entry_type(EntryType::Directory);
    header.set_size(0);
    archive.append_data(&mut header, name, io::empty())?;

    let mut entries: Vec<_> = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<_>>()?;
    entries.sort_unstable();
    for entry in entries {
        let path = directory.join(&entry);
        let name = name.join(&entry);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => append_directory(archive, &path, &name)?,
            Ok(metadata) if metadata.is_file() => append_file(archive, &path, &name)?,
            // 恢复时会拒绝含链接的归档，所以不能打进去。
            Ok(_) => tracing::warn!(path = %path.display(), "skipping a link or special file"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn append_file(archive: &mut Builder<impl Write>, path: &Path, name: &Path) -> io::Result<()> {
    let file = match File::open(path) {
        // 列目录之后被删掉的封面。
        Err(error)
            if error.kind() == io::ErrorKind::NotFound && name != Path::new("browser.db") =>
        {
            return Ok(())
        }
        file => file?,
    };
    let metadata = file.metadata()?;
    let mut header = Header::new_gnu();
    header.set_metadata(&metadata);
    archive.append_data(
        &mut header,
        name,
        Exactly {
            file,
            remaining: metadata.len(),
        },
    )
}

/// 正好读出文件头里写明的长度。文件中途变短时报错，否则后面的成员都会错位。
struct Exactly {
    file: File,
    remaining: u64,
}

impl Read for Exactly {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let wanted = buffer
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        let read = self.file.read(&mut buffer[..wanted])?;
        if read == 0 && wanted > 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "a file shrank while it was being archived",
            ));
        }
        self.remaining -= read as u64;
        Ok(read)
    }
}
