use rhetsim_plugin_abi::*;
use std::ffi::c_char;
use std::mem::{offset_of, size_of};

#[test]
fn abi_version_compatibility_rules() {
    assert!(abi_compatible(1, 0));
    assert!(!abi_compatible(2, 0));
    assert!(!abi_compatible(1, 1));
    assert!(!abi_compatible(0, 0));
}

#[test]
fn strings_and_error_buffers_are_bounded() {
    let view = RhStr::from_str("hello");
    assert_eq!(unsafe { view.to_str().unwrap() }, "hello");
    let mut buffer = [0u8; 4];
    let mut error = RhErrorV1::with_buffer(&mut buffer);
    error.set(RH_ERR_INVALID_CONFIG, "too long message");
    assert_eq!(error.code, RH_ERR_INVALID_CONFIG);
    assert_eq!(error.message_length, 4);
    assert_eq!(unsafe { error.message().unwrap() }, "too ");
    error.clear();
    assert_eq!(error.code, 0);
    assert!(unsafe { error.message() }.is_none());
}

#[test]
fn null_and_invalid_string_views_are_safe() {
    let invalid_bytes = [0xffu8];
    let invalid = RhStr {
        data: invalid_bytes.as_ptr() as *const c_char,
        len: invalid_bytes.len(),
    };
    assert!(unsafe { invalid.to_str() }.is_err());
    let null_nonempty = RhStr {
        data: std::ptr::null(),
        len: 4,
    };
    assert_eq!(unsafe { null_nonempty.to_str() }.unwrap(), "");
    assert!(null_nonempty.is_empty());
    assert_eq!(unsafe { RhStr::empty().to_string_lossy() }, "");
}

#[test]
fn error_messages_clamp_plugin_written_lengths() {
    let mut buffer = [0u8; 3];
    let mut error = RhErrorV1::with_buffer(&mut buffer);
    error.set(RH_ERR_INTERNAL, "abcdef");
    assert_eq!(error.message_length, 3);
    error.message_length = usize::MAX;
    assert_eq!(unsafe { error.message().unwrap() }, "abc");

    let mut empty = RhErrorV1::empty();
    empty.set(RH_ERR_INTERNAL, "ignored without buffer");
    assert_eq!(empty.code, RH_ERR_INTERNAL);
    assert_eq!(empty.message_length, 0);
    assert!(unsafe { empty.message() }.is_none());
}

#[test]
fn ffi_structs_have_expected_c_layout_shape() {
    assert_eq!(size_of::<RhStr>(), 2 * size_of::<usize>());
    assert_eq!(RH_CLASS_DESC_V1_BASE_SIZE, 112);
    assert_eq!(size_of::<RhClassDescV1>(), 128);
    assert_eq!(
        offset_of!(RhClassDescV1, profiles),
        RH_CLASS_DESC_V1_BASE_SIZE
    );
    assert_eq!(RH_CLASS_DESC_V1_PROFILES_END, size_of::<RhClassDescV1>());
    assert_eq!(offset_of!(RhErrorV1, code), 0);
    assert_eq!(offset_of!(RhHostApiV1, struct_size), 0);
    assert_eq!(offset_of!(RhHostUnitV1, userdata), 16);
    assert_eq!(offset_of!(RhPluginV1, class_count), 48);
    assert_eq!(offset_of!(RhPluginV1, classes), 56);
    assert_eq!(size_of::<RhUnitOpsV1>(), 72);
    assert_eq!(offset_of!(RhUnitOpsV1, create), 8);
    assert_eq!(offset_of!(RhUnitOpsV1, destroy), 16);
    assert_eq!(RH_MAX_CLASS_DESC_BYTES, 64 << 10);
    assert_eq!(RH_PLUGIN_ENTRY_SYMBOL, "rh_plugin_entry_v1");
}

#[test]
fn semver_parser_accepts_strict_semver_2() {
    for (text, major, minor, patch) in [
        ("0.0.0", 0, 0, 0),
        ("1.2.3", 1, 2, 3),
        ("0.1.0", 0, 1, 0),
        ("1.2.3-alpha", 1, 2, 3),
        ("1.2.3-alpha.1", 1, 2, 3),
        ("1.2.3-0A.is.legal", 1, 2, 3),
        ("1.2.3+build.5", 1, 2, 3),
        ("1.2.3-rc.1+build.5", 1, 2, 3),
        ("1.2.3+21AF26D3----117B344092BD", 1, 2, 3),
    ] {
        let version = parse_semver(text).unwrap_or_else(|error| panic!("{text}: {error}"));
        assert_eq!(
            (version.major, version.minor, version.patch),
            (major, minor, patch)
        );
    }
}

#[test]
fn semver_parser_rejects_malformed_versions() {
    for text in [
        "",
        "1",
        "1.2",
        "1.2.3.4",
        "01.2.3",
        "1.02.3",
        "1.2.03",
        "1.2.3-",
        "1.2.3+",
        "1.2.3-alpha..1",
        "1.2.3-01",
        "1.2.3-alpha_1",
        "1.2.3+build+extra",
        "1.2.3+build_1",
        "a.b.c",
        " 1.2.3",
        "1.2.3 ",
        "1.2.-3",
    ] {
        assert!(parse_semver(text).is_err(), "{text:?} must be rejected");
    }
}

#[test]
fn abi_policy_is_major_equal_and_minor_backward_compatible() {
    // Component SemVer is metadata only; ABI compatibility uses ABI fields.
    assert!(abi_compatible(RH_PLUGIN_ABI_MAJOR, 0));
    assert!(abi_compatible(RH_PLUGIN_ABI_MAJOR, RH_PLUGIN_ABI_MINOR));
    assert!(!abi_compatible(
        RH_PLUGIN_ABI_MAJOR,
        RH_PLUGIN_ABI_MINOR + 1
    ));
    assert!(!abi_compatible(RH_PLUGIN_ABI_MAJOR + 1, 0));
    assert_eq!(RH_MAX_TEXT_BYTES, 1 << 20);
    assert_eq!(RH_MAX_DMA_BYTES, 64 << 20);
    assert_eq!(RH_MAX_ERROR_BYTES, 4096);
}

fn header_macros(source: &str) -> std::collections::BTreeMap<String, String> {
    let mut macros = std::collections::BTreeMap::new();
    for line in source.lines() {
        let Some(rest) = line.trim().strip_prefix("#define ") else {
            continue;
        };
        let Some(end) = rest.find(char::is_whitespace) else {
            continue;
        };
        let (name, value) = rest.split_at(end);
        macros.insert(name.to_string(), value.trim().to_string());
    }
    macros
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MacroToken {
    Number(u32),
    Ident(String),
    LParen,
    RParen,
    Or,
    Shl,
    Mul,
}

fn tokenize_macro_expr(expr: &str) -> Vec<MacroToken> {
    let bytes = expr.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        match byte {
            b'(' => {
                tokens.push(MacroToken::LParen);
                index += 1;
            }
            b')' => {
                tokens.push(MacroToken::RParen);
                index += 1;
            }
            b'|' => {
                tokens.push(MacroToken::Or);
                index += 1;
            }
            b'*' => {
                tokens.push(MacroToken::Mul);
                index += 1;
            }
            b'<' if bytes.get(index + 1) == Some(&b'<') => {
                tokens.push(MacroToken::Shl);
                index += 2;
            }
            b'0'..=b'9' => {
                let start = index;
                while index < bytes.len() && bytes[index].is_ascii_digit() {
                    index += 1;
                }
                let value: u32 = expr[start..index]
                    .parse()
                    .expect("numeric macro literal fits u32");
                if index < bytes.len() && matches!(bytes[index], b'u' | b'U') {
                    index += 1;
                }
                tokens.push(MacroToken::Number(value));
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                let start = index;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
                {
                    index += 1;
                }
                tokens.push(MacroToken::Ident(expr[start..index].to_string()));
            }
            other => panic!(
                "unexpected character {:?} in macro expression {expr:?}",
                other as char
            ),
        }
    }
    tokens
}

struct MacroParser<'a> {
    tokens: Vec<MacroToken>,
    pos: usize,
    macros: &'a std::collections::BTreeMap<String, String>,
    depth: usize,
}

impl MacroParser<'_> {
    fn parse_or(&mut self) -> u32 {
        let mut value = self.parse_shift();
        while self.take(&MacroToken::Or) {
            value |= self.parse_shift();
        }
        value
    }

    fn parse_shift(&mut self) -> u32 {
        let mut value = self.parse_mul();
        while self.take(&MacroToken::Shl) {
            let shift = self.parse_mul();
            value = value.checked_shl(shift).expect("macro shift in range");
        }
        value
    }

    fn parse_mul(&mut self) -> u32 {
        let mut value = self.parse_primary();
        while self.take(&MacroToken::Mul) {
            value = value
                .checked_mul(self.parse_primary())
                .expect("macro multiply does not overflow");
        }
        value
    }

    fn parse_primary(&mut self) -> u32 {
        let token = self
            .tokens
            .get(self.pos)
            .cloned()
            .expect("unexpected end of macro expression");
        self.pos += 1;
        match token {
            MacroToken::Number(value) => value,
            MacroToken::Ident(name) => {
                assert!(self.depth < 16, "macro recursion too deep at {name}");
                let expr = self
                    .macros
                    .get(&name)
                    .unwrap_or_else(|| panic!("undefined numeric macro {name}"));
                let mut parser = MacroParser {
                    tokens: tokenize_macro_expr(expr),
                    pos: 0,
                    macros: self.macros,
                    depth: self.depth + 1,
                };
                let value = parser.parse_or();
                assert_eq!(
                    parser.pos,
                    parser.tokens.len(),
                    "trailing tokens in {name} = {expr:?}"
                );
                value
            }
            MacroToken::LParen => {
                let value = self.parse_or();
                assert!(
                    self.take(&MacroToken::RParen),
                    "missing ')' in macro expression"
                );
                value
            }
            other => panic!("unexpected token {other:?} in macro expression"),
        }
    }

    fn take(&mut self, expected: &MacroToken) -> bool {
        if self.tokens.get(self.pos) == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
}

fn eval_macro(macros: &std::collections::BTreeMap<String, String>, name: &str) -> u32 {
    let expr = macros
        .get(name)
        .unwrap_or_else(|| panic!("missing numeric macro {name} in C header"));
    let mut parser = MacroParser {
        tokens: tokenize_macro_expr(expr),
        pos: 0,
        macros,
        depth: 0,
    };
    let value = parser.parse_or();
    assert_eq!(
        parser.pos,
        parser.tokens.len(),
        "trailing tokens in {name} = {expr:?}"
    );
    value
}

#[test]
fn c_header_and_rust_constants_match() {
    let header = include_str!("../../../foundation/rhetsim-plugin-abi/include/rhetsim_plugin.h");
    let macros = header_macros(header);
    let expected = [
        ("RH_PLUGIN_ABI_MAJOR", RH_PLUGIN_ABI_MAJOR),
        ("RH_PLUGIN_ABI_MINOR", RH_PLUGIN_ABI_MINOR),
        ("RH_MAX_TEXT_BYTES", RH_MAX_TEXT_BYTES as u32),
        ("RH_MAX_DMA_BYTES", RH_MAX_DMA_BYTES as u32),
        ("RH_MAX_ERROR_BYTES", RH_MAX_ERROR_BYTES as u32),
        ("RH_MAX_CLASS_DESC_BYTES", RH_MAX_CLASS_DESC_BYTES as u32),
        ("RH_OK", RH_OK as u32),
        ("RH_ERR_INVALID_ARG", RH_ERR_INVALID_ARG as u32),
        ("RH_ERR_INVALID_CONFIG", RH_ERR_INVALID_CONFIG as u32),
        ("RH_ERR_NOT_SUPPORTED", RH_ERR_NOT_SUPPORTED as u32),
        ("RH_ERR_PANIC", RH_ERR_PANIC as u32),
        ("RH_ERR_INTERNAL", RH_ERR_INTERNAL as u32),
        ("RH_ERR_ADDRESS", RH_ERR_ADDRESS as u32),
        ("RH_ERR_IRQ", RH_ERR_IRQ as u32),
        ("RH_ERR_DMA", RH_ERR_DMA as u32),
        ("RH_ERR_CLOCK", RH_ERR_CLOCK as u32),
        ("RH_ERR_VERSION", RH_ERR_VERSION as u32),
        ("RH_ERR_BUSY", RH_ERR_BUSY as u32),
        ("RH_ERR_INVALID_STATE", RH_ERR_INVALID_STATE as u32),
        ("RH_LOG_ERROR", RH_LOG_ERROR),
        ("RH_LOG_WARN", RH_LOG_WARN),
        ("RH_LOG_INFO", RH_LOG_INFO),
        ("RH_LOG_DEBUG", RH_LOG_DEBUG),
        ("RH_LOG_TRACE", RH_LOG_TRACE),
        ("RH_CATEGORY_CPU", RH_CATEGORY_CPU),
        ("RH_CATEGORY_ACCELERATOR", RH_CATEGORY_ACCELERATOR),
        ("RH_CATEGORY_MEMORY", RH_CATEGORY_MEMORY),
        (
            "RH_CATEGORY_INTERRUPT_CONTROLLER",
            RH_CATEGORY_INTERRUPT_CONTROLLER,
        ),
        ("RH_CATEGORY_IO", RH_CATEGORY_IO),
        ("RH_CATEGORY_BUS", RH_CATEGORY_BUS),
        ("RH_CATEGORY_CACHE", RH_CATEGORY_CACHE),
        ("RH_CATEGORY_STORAGE", RH_CATEGORY_STORAGE),
        ("RH_CATEGORY_NET", RH_CATEGORY_NET),
        ("RH_CATEGORY_CHAR", RH_CATEGORY_CHAR),
        ("RH_CATEGORY_MISC", RH_CATEGORY_MISC),
        ("RH_ROLE_MMIO_DEVICE", RH_ROLE_MMIO_DEVICE),
        ("RH_ROLE_IRQ_SOURCE", RH_ROLE_IRQ_SOURCE),
        ("RH_ROLE_IRQ_SINK", RH_ROLE_IRQ_SINK),
        ("RH_ROLE_DMA_INITIATOR", RH_ROLE_DMA_INITIATOR),
        ("RH_ROLE_EXECUTABLE", RH_ROLE_EXECUTABLE),
        ("RH_ROLE_MEMORY", RH_ROLE_MEMORY),
        ("RH_ROLE_COMPOSITE", RH_ROLE_COMPOSITE),
        ("RH_ROLE_TIMING_MODEL", RH_ROLE_TIMING_MODEL),
        ("RH_ROLES_SUPPORTED_V1", RH_ROLES_SUPPORTED_V1),
        ("RH_CAP_EXECUTABLE", RH_CAP_EXECUTABLE),
        ("RH_CAP_ADDRESSABLE", RH_CAP_ADDRESSABLE),
        ("RH_CAP_IRQ_SOURCE", RH_CAP_IRQ_SOURCE),
        ("RH_CAP_IRQ_SINK", RH_CAP_IRQ_SINK),
        ("RH_CAP_COMPOSITE", RH_CAP_COMPOSITE),
        ("RH_CAP_DEBUGGABLE", RH_CAP_DEBUGGABLE),
        ("RH_CAP_SNAPSHOTTABLE", RH_CAP_SNAPSHOTTABLE),
        ("RH_CAP_TRANSACTIONAL", RH_CAP_TRANSACTIONAL),
        ("RH_CAP_TIMED", RH_CAP_TIMED),
        ("RH_CAPS_SUPPORTED_V1", RH_CAPS_SUPPORTED_V1),
        ("RH_FIDELITY_FUNCTIONAL", RH_FIDELITY_FUNCTIONAL),
        ("RH_FIDELITY_ANALYTICAL", RH_FIDELITY_ANALYTICAL),
        ("RH_FIDELITY_LOOSE", RH_FIDELITY_LOOSE),
        ("RH_FIDELITY_APPROXIMATE", RH_FIDELITY_APPROXIMATE),
        ("RH_FIDELITY_CYCLE_ACCURATE", RH_FIDELITY_CYCLE_ACCURATE),
        ("RH_CONCURRENCY_THREAD_SAFE", RH_CONCURRENCY_THREAD_SAFE),
        ("RH_CONCURRENCY_HOST_LOCKED", RH_CONCURRENCY_HOST_LOCKED),
        ("RH_CONCURRENCY_SINGLE_THREAD", RH_CONCURRENCY_SINGLE_THREAD),
    ];
    for (name, value) in expected {
        assert_eq!(
            eval_macro(&macros, name),
            value,
            "C header macro {name} differs from Rust constant"
        );
    }
    let mut header_roles: Vec<&str> = macros
        .keys()
        .filter(|name| name.starts_with("RH_ROLE_"))
        .map(String::as_str)
        .collect();
    header_roles.sort_unstable();
    assert_eq!(
        header_roles,
        vec![
            "RH_ROLE_COMPOSITE",
            "RH_ROLE_DMA_INITIATOR",
            "RH_ROLE_EXECUTABLE",
            "RH_ROLE_IRQ_SINK",
            "RH_ROLE_IRQ_SOURCE",
            "RH_ROLE_MEMORY",
            "RH_ROLE_MMIO_DEVICE",
            "RH_ROLE_TIMING_MODEL",
        ]
    );
    assert_eq!(
        RH_ROLES_SUPPORTED_V1,
        RH_ROLE_MMIO_DEVICE | RH_ROLE_IRQ_SOURCE | RH_ROLE_DMA_INITIATOR | RH_ROLE_MEMORY
    );
    assert_eq!(RH_ROLES_SUPPORTED_V1, 0x2b);
}
