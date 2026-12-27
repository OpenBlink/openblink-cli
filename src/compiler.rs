use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::Mutex;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CompileError {
    #[error("input source is empty")]
    EmptyInput,
    #[error("{filename}:{line}:{column}: source contains raw control byte 0x{byte:02x} (would truncate Prism lexer input)")]
    RawControlByte {
        filename: String,
        line: usize,
        column: usize,
        byte: u8,
    },
    #[error("{0}")]
    Mruby(String),
    #[error("internal compiler error: mruby returned invalid bytecode output")]
    InvalidOutput,
    #[error("internal compiler error: mruby compiler lock poisoned")]
    LockPoisoned,
}

struct MrbcBuf(*mut u8);

impl Drop for MrbcBuf {
    fn drop(&mut self) {
        // SAFETY: this guard only owns pointers returned by the C shim (or null).
        unsafe { openblink_mrbc_free(self.0.cast()) }
    }
}

extern "C" {
    fn openblink_mrbc_compile(
        src: *const c_char,
        src_len: usize,
        filename: *const c_char,
        flags: u8,
        out_buf: *mut *mut u8,
        out_len: *mut usize,
        err_msg: *mut *mut c_char,
    ) -> c_int;
    fn openblink_mrbc_free(ptr: *mut c_void);
    fn openblink_mrbc_version() -> *const c_char;
}

const OPENBLINK_MRBC_NO_EXT_OPS: u8 = 0x01;
const OPENBLINK_MRBC_NO_OPTIMIZE: u8 = 0x02;

// mruby 4.1's Prism allocator shares a process-global arena.
static COMPILER_LOCK: Mutex<()> = Mutex::new(());

/// Optional mruby compiler switches, mirroring `mrbc` flags added in mruby 4.0.
///
/// The local-variable section is always stripped from the output (equivalent
/// to `mrbc --remove-lv`) since mruby/c ignores it and it only inflates the
/// BLE transfer payload.
#[derive(Debug, Clone, Copy, Default)]
pub struct CompileOptions {
    /// Disallow OP_EXT1/2/3 extended opcodes (`mrbc --no-ext-ops`). Use for
    /// firmware whose mruby/c was built without `MRBC_SUPPORT_OP_EXT`.
    pub no_ext_ops: bool,
    /// Disable peephole optimizations (`mrbc --no-optimize`), mainly useful
    /// for diagnosing codegen issues.
    pub no_optimize: bool,
}

impl CompileOptions {
    fn flags(self) -> u8 {
        let mut flags = 0;
        if self.no_ext_ops {
            flags |= OPENBLINK_MRBC_NO_EXT_OPS;
        }
        if self.no_optimize {
            flags |= OPENBLINK_MRBC_NO_OPTIMIZE;
        }
        flags
    }
}

/// Returns the version of the statically linked mruby compiler, e.g. `mruby 4.0.0`.
pub fn mrbc_version() -> String {
    // SAFETY: the shim returns a pointer to a static, NUL-terminated string.
    unsafe {
        let ptr = openblink_mrbc_version();
        if ptr.is_null() {
            "mruby (unknown)".to_string()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

/// Compiles Ruby `source` into RITE bytecode (`.mrb`).
///
/// `filename` is only used to render `file:line:col: message` diagnostics.
pub fn compile_ruby(
    source: &str,
    filename: &str,
    options: CompileOptions,
) -> Result<Vec<u8>, CompileError> {
    if source.trim().is_empty() {
        return Err(CompileError::EmptyInput);
    }

    let bytes = source.as_bytes();
    if let Some(offset) = bytes
        .iter()
        .position(|byte| matches!(byte, 0x00 | 0x04 | 0x1a))
    {
        let mut lines = bytes[..offset].split(|&byte| byte == b'\n');
        let column = lines.next_back().unwrap_or_default().len() + 1;
        return Err(CompileError::RawControlByte {
            filename: filename.to_owned(),
            line: lines.count() + 1,
            column,
            byte: bytes[offset],
        });
    }

    let c_filename =
        CString::new(filename).unwrap_or_else(|_| CString::new("(input)").expect("valid cstring"));

    let mut out_buf: *mut u8 = std::ptr::null_mut();
    let mut out_len: usize = 0;
    let mut err_msg: *mut c_char = std::ptr::null_mut();

    let rc = {
        let _lock = COMPILER_LOCK
            .lock()
            .map_err(|_| CompileError::LockPoisoned)?;
        // SAFETY: we pass valid pointers/lengths; the source need not be NUL
        // terminated because the length is provided explicitly.
        unsafe {
            openblink_mrbc_compile(
                source.as_ptr() as *const c_char,
                source.len(),
                c_filename.as_ptr(),
                options.flags(),
                &mut out_buf,
                &mut out_len,
                &mut err_msg,
            )
        }
    };
    let output = MrbcBuf(out_buf);

    if rc != 0 {
        // SAFETY: the shim sets err_msg to a NUL-terminated C string or null.
        let message = unsafe {
            if err_msg.is_null() {
                "unknown mruby compile error".to_string()
            } else {
                let m = CStr::from_ptr(err_msg).to_string_lossy().into_owned();
                openblink_mrbc_free(err_msg as *mut c_void);
                m
            }
        };
        return Err(CompileError::Mruby(message));
    }

    if output.0.is_null() || out_len == 0 || out_len > isize::MAX as usize {
        return Err(CompileError::InvalidOutput);
    }

    // SAFETY: on success the shim returns out_len initialized bytes owned by output.
    Ok(unsafe { std::slice::from_raw_parts(output.0, out_len) }.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_concurrent_requests() {
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            let start = &start;
            for i in 0..4 {
                scope.spawn(move || {
                    let source = format!("puts 'thread {i}'\n").repeat(100);
                    start.wait();
                    for _ in 0..16 {
                        let bytes =
                            compile_ruby(&source, "test.rb", CompileOptions::default()).unwrap();
                        assert!(bytes.starts_with(b"RITE"));
                    }
                });
            }
        });
    }

    #[test]
    fn compiles_valid_program() {
        let bytes =
            compile_ruby("1 + 1\n", "test.rb", CompileOptions::default()).expect("should compile");
        assert!(bytes.starts_with(b"RITE"), "output must be a RITE binary");
        assert!(!bytes.is_empty());
    }

    #[test]
    fn rejects_raw_prism_eof_bytes_with_byte_column() {
        for byte in [0x00, 0x04, 0x1a] {
            let source = format!("puts 1\r\nputs '値' {}\r\nputs )\r\n", char::from(byte));
            let error = compile_ruby(&source, "test.rb", CompileOptions::default()).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("test.rb:2:12: source contains raw control byte 0x{byte:02x} (would truncate Prism lexer input)")
            );
        }
    }

    #[test]
    fn compiles_escaped_control_bytes() {
        let source = r#"puts "\0\x04\x1a""#;
        let bytes = compile_ruby(source, "test.rb", CompileOptions::default()).unwrap();
        assert!(bytes.starts_with(b"RITE"));
    }

    #[test]
    fn no_ext_ops_rejects_programs_requiring_extended_operands() {
        // >255 string-pool entries force OP_EXT1/2/3 opcodes in mruby 4.0.
        let mut src = String::from("a = []\n");
        for i in 0..300 {
            src.push_str(&format!("a << \"str{i}\"\n"));
        }
        src.push_str("a.size\n");

        compile_ruby(&src, "test.rb", CompileOptions::default()).expect("should compile");

        // mruby reports codegen errors only on stderr, so the FFI shim can
        // only observe the generic failure here.
        let err = compile_ruby(
            &src,
            "test.rb",
            CompileOptions {
                no_ext_ops: true,
                ..CompileOptions::default()
            },
        );
        assert!(
            matches!(err, Err(CompileError::Mruby(_))),
            "a program needing OP_EXT operands must fail with --no-ext-ops"
        );
    }

    #[test]
    fn no_optimize_changes_emitted_bytecode() {
        let src = "a = 1\nb = a + 2\nputs b\n";
        let default =
            compile_ruby(src, "test.rb", CompileOptions::default()).expect("should compile");
        let no_opt = compile_ruby(
            src,
            "test.rb",
            CompileOptions {
                no_optimize: true,
                ..CompileOptions::default()
            },
        )
        .expect("should compile");
        assert_ne!(
            default, no_opt,
            "--no-optimize must change the emitted bytecode"
        );
    }

    #[test]
    fn rejects_empty_input() {
        assert!(matches!(
            compile_ruby("   \n", "test.rb", CompileOptions::default()),
            Err(CompileError::EmptyInput)
        ));
    }

    #[test]
    fn reports_syntax_error_with_location() {
        let err = compile_ruby("def foo\n", "bad.rb", CompileOptions::default()).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("bad.rb"),
            "error should mention the filename: {msg}"
        );
    }

    #[test]
    fn can_compile_again_after_syntax_error() {
        let options = CompileOptions::default();
        assert!(compile_ruby("def unfinished\n", "test.rb", options).is_err());
        assert!(compile_ruby("puts 'café'\r\n", "test.rb", options)
            .unwrap()
            .starts_with(b"RITE0400"));
    }

    #[test]
    fn version_is_mruby_4() {
        assert!(
            mrbc_version().starts_with("mruby 4."),
            "got: {}",
            mrbc_version()
        );
    }
}
