use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::compiler::{self, CompileOptions};

pub fn run(file: &Path, output: Option<&Path>, options: CompileOptions) -> Result<()> {
    let source =
        fs::read_to_string(file).with_context(|| format!("failed to read {}", file.display()))?;
    let out_path = match output {
        Some(p) => p.to_path_buf(),
        None => file.with_extension("mrb"),
    };
    let destination = resolve_destination(file, &out_path)
        .with_context(|| format!("invalid output path {}", out_path.display()))?;
    let filename = file.to_string_lossy();

    let bytecode = compiler::compile_ruby(&source, &filename, options)
        .with_context(|| format!("failed to compile {}", file.display()))?;

    write_atomic(&destination, &bytecode)
        .with_context(|| format!("failed to write {}", out_path.display()))?;

    println!(
        "Compiled {} -> {} ({} bytes)",
        file.display(),
        out_path.display(),
        bytecode.len()
    );
    Ok(())
}

fn resolve_destination(input: &Path, output: &Path) -> Result<PathBuf> {
    if output.to_string_lossy().ends_with(std::path::is_separator) {
        bail!("output path must not end with a path separator");
    }
    let name = output.file_name().context("output path must name a file")?;
    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()?;
    let output = parent.join(name);

    match output.canonicalize() {
        Ok(destination) => {
            if !fs::metadata(&destination)?.is_file() {
                bail!("output path '{}' is not a regular file", output.display());
            }
            if same_file::is_same_file(input, &destination)? {
                bail!("input and output refer to the same file; refusing to overwrite the source");
            }
            Ok(destination)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => match output.symlink_metadata() {
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(output),
            Ok(_) => Err(err.into()),
            Err(err) => Err(err.into()),
        },
        Err(err) => Err(err.into()),
    }
}

fn write_atomic(destination: &Path, bytes: &[u8]) -> Result<()> {
    let parent = destination.parent().context("output path has no parent")?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".openblink-");
    #[cfg(unix)]
    let permissions = {
        use std::os::unix::fs::PermissionsExt;

        match fs::metadata(destination) {
            Ok(metadata) => Some(metadata.permissions()),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                builder.permissions(fs::Permissions::from_mode(0o666));
                None
            }
            Err(err) => return Err(err.into()),
        }
    };
    let mut temporary = builder.tempfile_in(parent)?;
    temporary.write_all(bytes)?;
    #[cfg(unix)]
    if let Some(permissions) = permissions {
        temporary.as_file().set_permissions(permissions)?;
    }
    temporary.persist(destination)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_atomic_removes_temporary_file_when_persist_fails() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("output.mrb");
        fs::create_dir(&destination).unwrap();

        let error = write_atomic(&destination, b"bytecode").unwrap_err();
        assert!(error.downcast_ref::<tempfile::PersistError>().is_some());
        drop(error);
        assert_eq!(
            fs::read_dir(dir.path())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>(),
            [destination]
        );
    }
}
