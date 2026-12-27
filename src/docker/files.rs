//! Read-only container filesystem access. All filesystem operations happen
//! inside the target, with its configured user and no host-side shell.
use super::{
    FileEntry,
    cli::{identifier, read},
};
use anyhow::{Context, Result, anyhow, ensure};

// Print NUL-separated metadata and names, including hidden entries. Unlike
// parsing ls output, this works with spaces, quotes and embedded newlines.
const LIST: &str = r#"
command -v stat >/dev/null || { echo 'stat is required' >&2; exit 1; }
cd "$1" || exit 1
[ -r . ] || { echo 'Cannot read this directory' >&2; exit 1; }
for entry in ./* ./.[!.]* ./..?*; do
    [ -e "$entry" ] || [ -L "$entry" ] || continue
    meta=$(stat -c '%A %s' "$entry") || exit 1
    printf '%s\0%s\0' "$meta" "$entry"
done
"#;

const PREVIEW: &str = r#"
[ -f "$1" ] && [ ! -L "$1" ] || { echo 'Only ordinary files can be previewed' >&2; exit 1; }
exec head -c 1048577 "$1"
"#;

fn exec(id: &str, path: &str, script: &'static str) -> Result<String> {
    ensure!(
        path.starts_with('/') && !path.contains('\0') && !path.split('/').any(|s| s == ".."),
        "Provide an absolute path inside the container."
    );
    // The requested path is a positional argument, never part of the script.
    let args = [
        "container",
        "exec",
        "--workdir",
        "/",
        "--",
        identifier(id, "container")?,
        "/bin/sh",
        "-c",
        script,
        "viewer",
        path,
    ];
    let out = read(&args, 20).map_err(|err| {
        anyhow!(
            "File browsing requires a running Linux container with /bin/sh, stat and head. {err}"
        )
    })?;
    Ok(out.stdout)
}

pub(super) fn parse_files(output: &str) -> Result<Vec<FileEntry>> {
    let mut fields = output.split_terminator('\0');
    let mut entries = Vec::new();
    while let Some(meta) = fields.next() {
        let name = fields.next().context("Missing container filename")?;
        let name = name
            .strip_prefix("./")
            .context("Unexpected container filename")?;
        let (mode, size) = meta.split_once(' ').context("Unexpected stat output")?;
        entries.push(FileEntry {
            name: name.to_owned(),
            is_dir: mode.starts_with('d'),
            size: size.parse()?,
            mode: mode.to_owned(),
        });
    }
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    Ok(entries)
}

pub fn files(id: &str, path: &str) -> Result<Vec<FileEntry>> {
    parse_files(&exec(id, path, LIST)?)
}

pub(super) fn preview(mut text: String) -> Result<String> {
    const LIMIT: usize = 1024 * 1024;
    const NOTICE: &str = "\n\n[Preview limited to 1 MiB]";
    ensure!(
        !text.contains('\0'),
        "This looks like a binary file. Only text files can be previewed."
    );
    if text.len() > LIMIT {
        text.truncate(text.floor_char_boundary(LIMIT - NOTICE.len()));
        text.push_str(NOTICE);
    }
    Ok(text)
}

pub fn read_file(id: &str, path: &str) -> Result<String> {
    preview(exec(id, path, PREVIEW)?)
}

// This fixture runs the Linux container script on the host. BSD stat has
// different flags, so macOS exercises the parser with captured data instead.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

    // Exercise the fixed shell scripts in a local fixture without starting a container.
    #[test]
    fn list_and_preview_literal_paths() {
        let root = std::env::temp_dir().join(format!(
            "viewer-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        ));
        fs::create_dir(&root).unwrap();
        let name = ".odd ' \" $(echo test)\nfilename";
        let file = root.join(name);
        fs::create_dir(root.join("folder")).unwrap();
        fs::write(&file, "example").unwrap();
        let link = root.join("pointer");
        symlink(&file, &link).unwrap();
        let run = |script: &str, path: &Path| {
            Command::new("/bin/sh")
                .args(["-c", script, "viewer"])
                .arg(path)
                .output()
                .unwrap()
        };
        let listing = run(LIST, &root);
        let content = run(PREVIEW, &file);
        let symlink = run(PREVIEW, &link);
        fs::remove_dir_all(&root).unwrap();
        assert!(listing.status.success());
        let files = parse_files(std::str::from_utf8(&listing.stdout).unwrap()).unwrap();
        assert_eq!(files.len(), 3);
        assert!(files[0].is_dir);
        assert_eq!(files[1].name, name);
        assert_eq!(files[1].size, 7);
        assert_eq!(content.stdout, b"example");
        assert!(!symlink.status.success());
    }
}
