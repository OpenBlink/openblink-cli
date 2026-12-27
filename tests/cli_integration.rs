use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn openblink(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_openblink"))
        .current_dir(dir)
        .args(args)
        .output()
        .expect("failed to run openblink")
}

fn assert_success(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn assert_error(output: Output, code: i32, message: &str) -> String {
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(code), "{stderr}");
    assert!(stderr.contains(message), "{stderr}");
    stderr
}

fn assert_rite(path: &Path) -> Vec<u8> {
    let bytes = fs::read(path).unwrap();
    assert!(bytes.len() >= 20, "{bytes:?}");
    assert_eq!(&bytes[..8], b"RITE0400");
    assert_eq!(&bytes[12..16], b"MATZ");
    bytes
}

fn assert_no_temporary_files(dir: &Path) {
    for entry in dir.read_dir().unwrap() {
        assert!(!entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".openblink-"));
    }
}

#[test]
fn help_and_version() {
    let dir = tempfile::tempdir().unwrap();
    let help = assert_success(openblink(dir.path(), &["--help"]));
    assert!(help.contains("Usage: openblink"));
    for command in ["scan", "blink", "compile", "console", "reset", "reload"] {
        assert!(
            help.split_whitespace().any(|word| word == command),
            "{help}"
        );
    }
    let version = assert_success(openblink(dir.path(), &["--version"]));
    assert!(version.contains(concat!("openblink ", env!("CARGO_PKG_VERSION"))));
    assert!(
        version.lines().any(|line| line == "mrbc: mruby 4.1.1"),
        "{version}"
    );
}

#[test]
fn compile_creates_and_replaces_rite_output() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("sample.rb");
    let destination = dir.path().join("sample.mrb");
    fs::write(&source, "puts 1\n").unwrap();
    let stdout = assert_success(openblink(dir.path(), &["compile", "sample.rb"]));
    assert!(
        stdout.contains("Compiled sample.rb -> sample.mrb"),
        "{stdout}"
    );
    let initial = assert_rite(&destination);
    fs::write(&source, "puts 'replacement'\n").unwrap();
    assert_success(openblink(
        dir.path(),
        &["compile", "sample.rb", "-o", "./sample.mrb"],
    ));
    assert_ne!(assert_rite(&destination), initial);
    assert_no_temporary_files(dir.path());
}

#[test]
fn compile_rejects_output_paths_with_trailing_separators() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("result.mrb");
    fs::write(dir.path().join("input.rb"), "puts 1").unwrap();
    fs::write(&destination, b"original").unwrap();

    for separator in ['/', '\\']
        .into_iter()
        .filter(|&c| std::path::is_separator(c))
    {
        let output = format!("result.mrb{separator}");
        assert_error(
            openblink(dir.path(), &["compile", "input.rb", "-o", &output]),
            1,
            "output path must not end with a path separator",
        );
        assert_eq!(fs::read(&destination).unwrap(), b"original");
    }
    assert_no_temporary_files(dir.path());
}

#[test]
#[cfg(unix)]
fn compile_uses_normal_creation_permissions_and_preserves_existing_mode() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("input.rb");
    let destination = dir.path().join("input.mrb");
    fs::write(&source, "puts 1").unwrap();
    let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;

    assert_success(openblink(dir.path(), &["compile", "input.rb"]));
    assert_eq!(mode(&destination), mode(&source));

    fs::set_permissions(&destination, fs::Permissions::from_mode(0o644)).unwrap();
    assert_success(openblink(dir.path(), &["compile", "input.rb"]));
    assert_eq!(mode(&destination), 0o644);
}

#[test]
fn compile_supports_options() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("simple.rb"), "a = 1\nb = a + 2\nputs b\n").unwrap();
    assert_success(openblink(
        dir.path(),
        &["compile", "simple.rb", "--no-ext-ops"],
    ));
    let normal = assert_rite(&dir.path().join("simple.mrb"));
    assert_success(openblink(
        dir.path(),
        &["compile", "simple.rb", "--no-optimize"],
    ));
    assert_ne!(assert_rite(&dir.path().join("simple.mrb")), normal);

    let mut extended = "a = []\n".to_owned();
    for index in 0..300 {
        extended.push_str(&format!("a << 'str{index}'\n"));
    }
    fs::write(dir.path().join("extended.rb"), extended).unwrap();
    assert_success(openblink(dir.path(), &["compile", "extended.rb"]));
    let output = dir.path().join("extended.mrb");
    let before = assert_rite(&output);
    assert_error(
        openblink(dir.path(), &["compile", "extended.rb", "--no-ext-ops"]),
        1,
        "failed to compile",
    );
    assert_eq!(fs::read(output).unwrap(), before);
}

#[test]
fn compile_refuses_source_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let source = b"puts 1\n";
    fs::create_dir(dir.path().join("subdir")).unwrap();
    fs::write(dir.path().join("same.rb"), source).unwrap();
    fs::write(dir.path().join("default.mrb"), source).unwrap();
    fs::hard_link(dir.path().join("same.rb"), dir.path().join("hardlink.mrb")).unwrap();
    for args in [
        &["compile", "same.rb", "-o", "same.rb"][..],
        &["compile", "same.rb", "-o", "subdir/../same.rb"][..],
        &["compile", "same.rb", "-o", "hardlink.mrb"][..],
        &["compile", "default.mrb"][..],
    ] {
        assert_error(
            openblink(dir.path(), args),
            1,
            "input and output refer to the same file",
        );
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("same.rb", dir.path().join("alias.mrb")).unwrap();
        assert_error(
            openblink(dir.path(), &["compile", "same.rb", "-o", "alias.mrb"]),
            1,
            "input and output refer to the same file",
        );
    }
    for name in ["same.rb", "default.mrb", "hardlink.mrb"] {
        assert_eq!(fs::read(dir.path().join(name)).unwrap(), source);
    }
    assert_no_temporary_files(dir.path());
}

#[test]
fn compile_reports_input_errors_and_recovers_on_next_invocation() {
    let dir = tempfile::tempdir().unwrap();
    assert_error(
        openblink(dir.path(), &["compile", "missing.rb"]),
        1,
        "failed to read missing.rb",
    );
    fs::write(dir.path().join("invalid.rb"), [0xFF]).unwrap();
    let error = assert_error(
        openblink(dir.path(), &["compile", "invalid.rb"]),
        1,
        "failed to read invalid.rb",
    );
    assert!(error.contains("valid UTF-8"), "{error}");
    fs::write(dir.path().join("empty.rb"), " \r\n").unwrap();
    assert_error(
        openblink(dir.path(), &["compile", "empty.rb"]),
        1,
        "input source is empty",
    );

    fs::write(dir.path().join("bad.rb"), "def unfinished\n").unwrap();
    let error = assert_error(
        openblink(dir.path(), &["compile", "bad.rb"]),
        1,
        "failed to compile bad.rb",
    );
    assert!(
        error.lines().any(|line| {
            line.trim_start()
                .strip_prefix("bad.rb:")
                .is_some_and(|location| {
                    let mut fields = location.splitn(3, ':');
                    fields.next().is_some_and(|n| n.parse::<u32>().is_ok())
                        && fields.next().is_some_and(|n| n.parse::<u32>().is_ok())
                        && fields.next().is_some_and(|s| !s.trim().is_empty())
                })
        }),
        "{error}"
    );
    for name in ["missing.mrb", "invalid.mrb", "empty.mrb", "bad.mrb"] {
        assert!(!dir.path().join(name).exists());
    }
    fs::write(
        dir.path().join("bad.rb"),
        "puts 'café 🌍'\r\nputs '日本語'\r\n",
    )
    .unwrap();
    assert_success(openblink(dir.path(), &["compile", "bad.rb"]));
    assert_rite(&dir.path().join("bad.mrb"));
}

#[test]
fn compile_cleans_up_temporary_output_when_replacement_fails() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("output.mrb");
    fs::create_dir(&destination).unwrap();
    fs::write(dir.path().join("input.rb"), "puts 1").unwrap();
    assert_error(
        openblink(dir.path(), &["compile", "input.rb", "-o", "output.mrb"]),
        1,
        "output.mrb",
    );
    assert!(destination.is_dir());
    assert_no_temporary_files(dir.path());
}

#[test]
fn blank_device_selectors_fail_before_reading_or_discovering() {
    let dir = tempfile::tempdir().unwrap();
    for selector in ["", " \t"] {
        for command in [
            &["blink", "missing.rb"][..],
            &["console"],
            &["reload"],
            &["reset"],
        ] {
            let mut args = command.to_vec();
            args.extend(["--device", selector]);
            let output = openblink(dir.path(), &args);
            assert!(output.stdout.is_empty(), "{output:?}");
            assert_error(
                output,
                2,
                "device selector must not be empty or whitespace-only",
            );
        }
    }
}

#[test]
fn invalid_slots_are_clap_errors_before_reading_or_discovering() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["blink", "missing.rb", "--slot", "3"][..],
        &["reset", "--slot", "3"][..],
    ] {
        let output = openblink(dir.path(), args);
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_error(output, 2, "invalid value '3' for '--slot <SLOT>'");
    }
}

#[test]
fn blink_rejects_oversized_bytecode_before_ble() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = "a = []\n".to_owned();
    let padding = "a".repeat(256);
    for index in 0..300 {
        source.push_str(&format!("a << '{index}{padding}'\n"));
    }
    fs::write(dir.path().join("large.rb"), source).unwrap();
    let output = openblink(dir.path(), &["blink", "large.rb"]);
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_error(output, 1, "program exceeds 65535 bytes");
}
