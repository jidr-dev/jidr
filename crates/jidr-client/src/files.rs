//! Files for commands on a remote host (D53). A command that takes a path
//! names a file on the daemon's machine, so on a remote connection the client
//! uploads each `in` path through `transfer.*` first, hands the command the
//! path inside the server's transfers folder, and downloads each `out` path
//! afterwards. Which params are paths comes from `commands.list` (`paths`).
//! On a local connection none of this happens.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jidr_core::provider::{CommandSpec, PathDir, PathNote};
use jidr_core::{ErrorCode, JidrError, JidrResult, Job, ResultExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::{Client, is_lost};

/// SHA-256 of no bytes: the probe that finds the transfers folder.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
/// How often an upload or download starts over after the connection broke.
const ATTEMPTS: usize = 5;

/// What a client remembers about its server between calls.
#[derive(Debug, Default)]
pub(crate) struct FileState {
    specs: OnceCell<BTreeMap<String, CommandSpec>>,
    checked: OnceCell<()>,
    dir: OnceCell<PathBuf>,
}

/// A command's params once its `in` files are on the server, and what is left
/// to do when it has run: [`finish`](Self::finish) fetches the `out` files and
/// removes every copy from the server's transfers folder.
#[derive(Debug, Default)]
pub struct Prepared {
    params: Value,
    uploads: Vec<String>,
    outputs: Vec<Output>,
}

#[derive(Debug)]
enum Output {
    /// The caller named a local file: the command wrote `server`.
    Given {
        key: String,
        server: String,
        local: PathBuf,
    },
    /// The caller named none: the server picked a file, named in the result.
    Omitted { key: String },
}

impl Prepared {
    /// The params to send: the same as given on a local connection, with
    /// server paths for the files on a remote one.
    pub fn params(&self) -> &Value {
        &self.params
    }

    /// Fetches the `out` files to the local paths the caller gave (or, for an
    /// output the caller left out, into the client's own capture folder under
    /// the server's file name), deletes the server's copies, `in` uploads
    /// included, and returns `result` with those paths made local.
    pub async fn finish(self, client: &Client, mut result: Value) -> JidrResult<Value> {
        let mut stale = self.uploads;
        let mut outcome = Ok(());
        for output in self.outputs {
            let (key, server, local) = match output {
                Output::Given { key, server, local } => (key, server, local),
                Output::Omitted { key } => {
                    let Some((key, server)) = result_path(&result, &key) else {
                        continue;
                    };
                    let local = capture_local(&server);
                    (key, server, local)
                }
            };
            stale.push(server.clone());
            if outcome.is_ok() {
                match client.download(&server, &local).await {
                    Ok(()) => {
                        if let Some(fields) = result.as_object_mut() {
                            // The result may name the file under another key
                            // than the param (`device.logs`: `output` / `path`).
                            for field in fields.values_mut() {
                                if field.as_str() == Some(server.as_str()) {
                                    *field = json!(local);
                                }
                            }
                            fields.insert(key, json!(local));
                        }
                    }
                    Err(e) => outcome = Err(e),
                }
            }
        }
        client.delete_all(&stale).await;
        outcome.map(|()| result)
    }

    /// Removes the server's copies when the command failed or never ran.
    pub async fn discard(self, client: &Client) {
        let mut stale = self.uploads;
        for output in &self.outputs {
            if let Output::Given { server, .. } = output {
                stale.push(server.clone());
            }
        }
        client.delete_all(&stale).await;
    }
}

impl Client {
    /// Runs `method` like [`run`](Self::run), moving its files: on a remote
    /// host each `in` path in `params` (a file, a folder, which is zipped, or
    /// an array of them) is uploaded first, and each `out` path is downloaded
    /// to the local path in `params` afterwards. An `out` path left out is
    /// saved to the client's own capture folder under the server's file name.
    /// The returned result names the local files. The server's copies, uploads
    /// included, are deleted when the command or its job has ended. On a local
    /// connection this is `run`.
    pub async fn run_with_files(
        &self,
        method: &str,
        params: Value,
        on_progress: impl Fn(&Job),
    ) -> JidrResult<Value> {
        let prepared = self.prepare_files(method, params).await?;
        match self
            .run(method, prepared.params().clone(), on_progress)
            .await
        {
            Ok(result) => prepared.finish(self, result).await,
            Err(e) => {
                prepared.discard(self).await;
                Err(e)
            }
        }
    }

    /// The first half of [`run_with_files`](Self::run_with_files), for a
    /// command the caller follows and stops itself (`media.record` and the
    /// other `record` commands): send `prepared.params()`, and when the
    /// command has ended pass its result to [`Prepared::finish`] (or call
    /// [`Prepared::discard`] if it failed).
    pub async fn prepare_files(&self, method: &str, params: Value) -> JidrResult<Prepared> {
        let mut prepared = Prepared::default();
        let spec = if self.is_remote() {
            self.command_specs()
                .await?
                .get(method)
                .filter(|s| !s.paths.is_empty() && s.path_note != Some(PathNote::LocalFolder))
                .cloned()
        } else {
            None
        };
        let Some(spec) = spec else {
            prepared.params = params;
            return Ok(prepared);
        };
        let mut params = params;
        let moved = self.move_in(&spec, &mut params, &mut prepared).await;
        prepared.params = params;
        match moved {
            Ok(()) => Ok(prepared),
            Err(e) => {
                prepared.discard(self).await;
                Err(e)
            }
        }
    }

    /// `commands.list`, read once per client.
    async fn command_specs(&self) -> JidrResult<&BTreeMap<String, CommandSpec>> {
        self.files
            .specs
            .get_or_try_init(|| async {
                let list = self.call("commands.list", json!({})).await?;
                let list: Vec<CommandSpec> =
                    serde_json::from_value(list).ctx(ErrorCode::Unexpected, "decoding commands")?;
                Ok(list.into_iter().map(|s| (s.id.clone(), s)).collect())
            })
            .await
    }

    /// Uploads the `in` params and points the `out` params into the server's
    /// transfers folder.
    async fn move_in(
        &self,
        spec: &CommandSpec,
        params: &mut Value,
        prepared: &mut Prepared,
    ) -> JidrResult<()> {
        let given = |params: &Value, param: &str| {
            params
                .get(param)
                .filter(|v| !v.is_null())
                .cloned()
                .map(|v| (param.to_owned(), v))
        };
        let wanted = spec
            .paths
            .iter()
            .any(|(p, d)| *d == PathDir::Out || given(params, p).is_some());
        if !wanted {
            return Ok(());
        }
        // An older server gets the "needs server version …" message.
        self.files
            .checked
            .get_or_try_init(|| self.require_command("transfer.upload"))
            .await?;
        for (param, dir) in &spec.paths {
            match (dir, given(params, param)) {
                (PathDir::In, Some((_, value))) => {
                    params[param.as_str()] = self.send_value(value, prepared).await?;
                }
                (PathDir::Out, Some((_, Value::String(local)))) => {
                    let dir = self.transfers_dir().await?;
                    let name = Path::new(&local)
                        .file_name()
                        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
                    let server = dir
                        .join(format!("{}-{name}", Uuid::new_v4().simple()))
                        .to_string_lossy()
                        .into_owned();
                    params[param.as_str()] = json!(server);
                    prepared.outputs.push(Output::Given {
                        key: param.clone(),
                        server,
                        local: PathBuf::from(local),
                    });
                }
                (PathDir::Out, None) => prepared
                    .outputs
                    .push(Output::Omitted { key: param.clone() }),
                _ => {}
            }
        }
        Ok(())
    }

    /// A path param's value with every local path replaced by its server
    /// path (an array is handled per entry).
    async fn send_value(&self, value: Value, prepared: &mut Prepared) -> JidrResult<Value> {
        match value {
            Value::String(local) => Ok(json!(self.send_path(Path::new(&local), prepared).await?)),
            Value::Array(entries) => {
                let mut sent = Vec::with_capacity(entries.len());
                for entry in entries {
                    sent.push(match entry {
                        Value::String(local) => {
                            json!(self.send_path(Path::new(&local), prepared).await?)
                        }
                        other => other,
                    });
                }
                Ok(Value::Array(sent))
            }
            other => Ok(other),
        }
    }

    /// Uploads a file, or a folder zipped first, and returns its server path.
    async fn send_path(&self, local: &Path, prepared: &mut Prepared) -> JidrResult<String> {
        let meta = std::fs::metadata(local).map_err(|e| open_error(local, &e))?;
        let (file, _zip) = if meta.is_dir() {
            let local = local.to_owned();
            let zipped = tokio::task::spawn_blocking(move || zip_folder(&local))
                .await
                .ctx(ErrorCode::Unexpected, "zipping a folder")??;
            (zipped.file.clone(), Some(zipped))
        } else {
            (local.to_owned(), None)
        };
        let server = self.upload(&file).await?;
        prepared.uploads.push(server.clone());
        Ok(server)
    }

    /// `transfer.upload`, `write`s from the offset the server holds, `finish`.
    /// A connection that breaks meanwhile resumes where the server stopped.
    async fn upload(&self, file: &Path) -> JidrResult<String> {
        let name = upload_name(file);
        let path = file.to_owned();
        let (size, sha256) = tokio::task::spawn_blocking(move || hash_file(&path))
            .await
            .ctx(ErrorCode::Unexpected, "hashing a file")??;
        let mut attempt = 1;
        loop {
            match self.upload_once(file, &name, size, &sha256).await {
                Err(e) if is_lost(&e) && attempt < ATTEMPTS => {
                    attempt += 1;
                    self.wait_connected().await;
                }
                done => return done,
            }
        }
    }

    async fn upload_once(
        &self,
        file: &Path,
        name: &str,
        size: u64,
        sha256: &str,
    ) -> JidrResult<String> {
        let up = self
            .call(
                "transfer.upload",
                json!({ "name": name, "size": size, "sha256": sha256 }),
            )
            .await?;
        let field = |k: &str| up.get(k).cloned().unwrap_or(Value::Null);
        let (Some(id), Some(path)) = (field("id").as_str().map(str::to_owned), up["path"].as_str())
        else {
            return Err(JidrError::unexpected("bad transfer.upload reply"));
        };
        if let Some(dir) = Path::new(path).parent().and_then(Path::parent) {
            let _ = self.files.dir.set(dir.to_owned());
        }
        let chunk = field("chunk_size").as_u64().unwrap_or(1 << 20).max(1);
        let mut offset = field("offset").as_u64().unwrap_or(0);
        // Nothing to read (and no file) when the server already has it all.
        let mut open = None;
        if offset < size {
            open = Some(
                tokio::fs::File::open(file)
                    .await
                    .map_err(|e| open_error(file, &e))?,
            );
        }
        let mut buf = Vec::new();
        while let Some(f) = open.as_mut().filter(|_| offset < size) {
            let len = chunk.min(size - offset) as usize;
            buf.resize(len, 0);
            let read = async {
                f.seek(std::io::SeekFrom::Start(offset)).await?;
                f.read_exact(&mut buf).await
            };
            read.await
                .ctx(ErrorCode::Unexpected, format!("reading {}", file.display()))?;
            let sent = self
                .call(
                    "transfer.write",
                    json!({ "id": id, "offset": offset, "data": STANDARD.encode(&buf) }),
                )
                .await;
            offset = match sent {
                Ok(v) => v["offset"].as_u64().unwrap_or(offset + len as u64),
                // The server holds another amount than we think: go on from there.
                Err(e)
                    if e.data.as_ref().and_then(|d| d["reason"].as_str())
                        == Some("offset_mismatch") =>
                {
                    match e.data.as_ref().and_then(|d| d["offset"].as_u64()) {
                        Some(held) => held,
                        None => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            };
        }
        let done = self.call("transfer.finish", json!({ "id": id })).await?;
        Ok(done["path"].as_str().unwrap_or(path).to_owned())
    }

    /// The server's transfers folder: from an upload's path, else found with
    /// an upload of no bytes (removed again).
    async fn transfers_dir(&self) -> JidrResult<PathBuf> {
        self.files
            .dir
            .get_or_try_init(|| async {
                let probe = self
                    .upload_once(Path::new(""), "probe", 0, EMPTY_SHA256)
                    .await?;
                let folder = Path::new(&probe).parent().map(Path::to_owned);
                let dir = folder
                    .as_deref()
                    .and_then(Path::parent)
                    .map(Path::to_owned)
                    .ok_or_else(|| JidrError::unexpected("bad transfer.finish reply"))?;
                if let Some(folder) = folder {
                    self.delete_all(&[folder.to_string_lossy().into_owned()])
                        .await;
                }
                Ok(dir)
            })
            .await
            .cloned()
    }

    /// `transfer.read` until `eof` into `local` (through a part file), after a
    /// break from the offset reached.
    async fn download(&self, server: &str, local: &Path) -> JidrResult<()> {
        let part = part_path(local);
        let done = self.download_into(server, local, &part).await;
        if done.is_err() {
            let _ = tokio::fs::remove_file(&part).await;
        }
        done
    }

    async fn download_into(&self, server: &str, local: &Path, part: &Path) -> JidrResult<()> {
        let write = |what: &str| format!("{what} {}", local.display());
        if let Some(dir) = local.parent().filter(|d| !d.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(dir)
                .await
                .ctx(ErrorCode::Usage, write("creating the folder of"))?;
        }
        let mut f = tokio::fs::File::create(part)
            .await
            .ctx(ErrorCode::Usage, write("creating"))?;
        let mut offset = 0u64;
        let mut attempt = 1;
        loop {
            let read = self
                .call("transfer.read", json!({ "path": server, "offset": offset }))
                .await;
            let v = match read {
                Ok(v) => v,
                Err(e) if is_lost(&e) && attempt < ATTEMPTS => {
                    attempt += 1;
                    self.wait_connected().await;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let data = STANDARD
                .decode(v["data"].as_str().unwrap_or_default())
                .ctx(ErrorCode::Unexpected, "decoding transfer.read")?;
            f.write_all(&data)
                .await
                .ctx(ErrorCode::Unexpected, write("writing"))?;
            offset += data.len() as u64;
            if v["eof"].as_bool().unwrap_or(false) {
                break;
            }
            if data.is_empty() {
                return Err(JidrError::unexpected("transfer.read answered no bytes"));
            }
        }
        f.flush()
            .await
            .ctx(ErrorCode::Unexpected, write("writing"))?;
        drop(f);
        tokio::fs::rename(part, local)
            .await
            .ctx(ErrorCode::Unexpected, write("writing"))
    }

    /// Best effort: a copy that is already gone, or a server that went away,
    /// leaves the hourly cleanup of the folder to do it.
    async fn delete_all(&self, paths: &[String]) {
        for path in paths {
            let _ = self.call("transfer.delete", json!({ "path": path })).await;
        }
    }
}

/// The server path in `result` that an omitted output left, and its key: the
/// param's own name, else `path`.
fn result_path(result: &Value, param: &str) -> Option<(String, String)> {
    [param, "path"].into_iter().find_map(|key| {
        let path = result.get(key)?.as_str()?;
        Some((key.to_owned(), path.to_owned()))
    })
}

/// Where an omitted output is saved: the client's own capture folder for its
/// kind of file, under the server's file name.
fn capture_local(server: &str) -> PathBuf {
    let name = Path::new(server)
        .file_name()
        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    let ext = Path::new(&name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let sub = match ext.as_str() {
        "png" | "jpg" | "jpeg" => "Pictures",
        "mp4" | "mov" | "webm" if cfg!(target_os = "macos") => "Movies",
        "mp4" | "mov" | "webm" => "Videos",
        _ => "Downloads",
    };
    unused_name(&jidr_core::paths::capture_dir(sub), &name)
}

/// `dir/name`, or `dir/<stem> 2.<ext>` and so on when that file exists.
fn unused_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match Path::new(name).extension() {
        Some(e) => (
            Path::new(name)
                .file_stem()
                .map_or_else(String::new, |s| s.to_string_lossy().into_owned()),
            format!(".{}", e.to_string_lossy()),
        ),
        None => (name.to_owned(), String::new()),
    };
    (2..)
        .map(|n| dir.join(format!("{stem} {n}{ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

fn part_path(local: &Path) -> PathBuf {
    let name = local
        .file_name()
        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    local.with_file_name(format!(".{name}.jidr-part"))
}

fn open_error(path: &Path, e: &std::io::Error) -> JidrError {
    if e.kind() == std::io::ErrorKind::NotFound {
        JidrError::not_found(format!("{} does not exist", path.display()))
    } else {
        JidrError::unexpected(format!("cannot read {}: {e}", path.display()))
    }
}

/// The file's name as `transfer.upload` takes it: one component without the
/// characters the server refuses.
fn upload_name(file: &Path) -> String {
    let name: String = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '"' | '<' | '>' | '|' | '?' | '*') || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    if name.is_empty() || name == "." || name == ".." {
        "file".to_owned()
    } else {
        name
    }
}

/// The size and SHA-256 of a file.
fn hash_file(path: &Path) -> JidrResult<(u64, String)> {
    let mut f = std::fs::File::open(path).map_err(|e| open_error(path, &e))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = f
            .read(&mut buf)
            .ctx(ErrorCode::Unexpected, format!("reading {}", path.display()))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, hex::encode(hash.finalize())))
}

/// A zip of a folder in a folder of its own, removed when dropped.
#[derive(Debug)]
struct Zipped {
    file: PathBuf,
    dir: PathBuf,
}

impl Drop for Zipped {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Zips `folder` as `<name>.zip`, keeping the folder's own name as the top
/// entry (`Foo.app/…`), so `simulator.install` finds the `.app` in it.
/// Entries are sorted and carry no time, so the same folder zips to the same
/// bytes and a second upload is skipped by its hash.
fn zip_folder(folder: &Path) -> JidrResult<Zipped> {
    let top = folder
        .canonicalize()
        .ok()
        .as_deref()
        .and_then(Path::file_name)
        .or_else(|| folder.file_name())
        .map_or_else(|| "folder".into(), |n| n.to_string_lossy().into_owned());
    let dir = std::env::temp_dir().join(format!("jidr-upload-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).ctx(ErrorCode::Unexpected, "creating a temporary folder")?;
    let file = dir.join(format!("{}.zip", upload_name(Path::new(&top))));
    let zipped = Zipped {
        file: file.clone(),
        dir,
    };
    let out = std::fs::File::create(&file).ctx(ErrorCode::Unexpected, "creating the zip")?;
    let mut zip = zip::ZipWriter::new(out);
    zip_entry(&mut zip, folder, &top)?;
    zip.finish().ctx(ErrorCode::Unexpected, "writing the zip")?;
    Ok(zipped)
}

fn zip_entry(zip: &mut zip::ZipWriter<std::fs::File>, path: &Path, name: &str) -> JidrResult<()> {
    let what = |e: &dyn std::fmt::Display| format!("zipping {}: {e}", path.display());
    let meta = std::fs::symlink_metadata(path).map_err(|e| open_error(path, &e))?;
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .last_modified_time(zip::DateTime::default());
    #[cfg(unix)]
    let opts = {
        use std::os::unix::fs::PermissionsExt;
        opts.unix_permissions(meta.permissions().mode() & 0o7777)
    };
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path).map_err(|e| JidrError::unexpected(what(&e)))?;
        zip.add_symlink(name, target.to_string_lossy(), opts)
            .map_err(|e| JidrError::unexpected(what(&e)))?;
    } else if meta.is_dir() {
        zip.add_directory(format!("{name}/"), opts)
            .map_err(|e| JidrError::unexpected(what(&e)))?;
        let mut children = std::fs::read_dir(path)
            .and_then(|d| {
                d.map(|e| e.map(|e| e.file_name()))
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|e| JidrError::unexpected(what(&e)))?;
        children.sort();
        for child in children {
            let child_name = format!("{name}/{}", child.to_string_lossy());
            zip_entry(zip, &path.join(&child), &child_name)?;
        }
    } else {
        zip.start_file(name, opts)
            .map_err(|e| JidrError::unexpected(what(&e)))?;
        let mut f = std::fs::File::open(path).map_err(|e| open_error(path, &e))?;
        std::io::copy(&mut f, zip).map_err(|e| JidrError::unexpected(what(&e)))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_omitted_output_keeps_the_servers_name() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            unused_name(tmp.path(), "Pixel 2026.png"),
            tmp.path().join("Pixel 2026.png")
        );
        std::fs::write(tmp.path().join("Pixel 2026.png"), b"x").unwrap();
        assert_eq!(
            unused_name(tmp.path(), "Pixel 2026.png"),
            tmp.path().join("Pixel 2026 2.png")
        );
        let local = capture_local("/srv/transfers/Pixel 2026.png");
        assert!(local.starts_with(jidr_core::paths::capture_dir("Pictures")));
    }

    #[test]
    fn the_result_key_is_the_param_then_path() {
        let r = json!({ "path": "/t/a.png", "local": "/t/b" });
        assert_eq!(
            result_path(&r, "local"),
            Some(("local".into(), "/t/b".into()))
        );
        assert_eq!(
            result_path(&r, "output"),
            Some(("path".into(), "/t/a.png".into()))
        );
        assert_eq!(result_path(&json!({ "inline": 1 }), "path"), None);
    }

    #[test]
    fn upload_names_are_one_safe_component() {
        assert_eq!(upload_name(Path::new("/a/b:c?.apk")), "b-c-.apk");
        assert_eq!(upload_name(Path::new("..")), "file");
    }
}
