use rhetsim_cli::options_generated;

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[test]
fn usage_lists_sections_and_user_options() {
    let text = options_generated::usage_text();
    assert!(text.starts_with("Usage:"));
    for needle in [
        "General options:",
        "Boot and machine:",
        "Devices and networking:",
        "Debug and trace:",
        "Fidelity and performance:",
        "Platform devices:",
        "x86 and heterogeneous:",
        "Quick mode:",
        "--help-all",
        "--version",
        "--list-machines",
        "--list-units",
        "--print-models",
        "--json",
        "--schema",
        "--kpu-model <model>",
        "-machine <name>",
        "-nographic",
        "--batch",
    ] {
        assert!(text.contains(needle), "usage is missing {needle:?}");
    }
    for hidden in [
        "Test hooks:",
        "Manifest inspection:",
        "--dump-mem",
        "--child-stop-marker",
        "--print-expanded",
        "--dev-monitor",
    ] {
        assert!(!text.contains(hidden), "user help leaks {hidden:?}");
    }
}

#[test]
fn help_all_and_topic_help_filter_by_audience() {
    let all = options_generated::help_text(true, None).expect("help all");
    for needle in [
        "Manifest inspection:",
        "--print-expanded",
        "--list-domains",
        "--dev-monitor",
    ] {
        assert!(all.contains(needle), "help-all is missing {needle:?}");
    }
    for hidden in [
        "Test hooks:",
        "--dump-mem <addr:len>",
        "--child-uart-input-at <domain>:<ms>:<path>",
        "--child-stop-marker <domain>:<marker>",
        "--k230-media-frames <N>",
        "--report-json <path>",
    ] {
        assert!(!all.contains(hidden), "CLI help-all leaks {hidden:?}");
    }
    let boot = options_generated::help_text(false, Some("boot")).expect("boot help");
    assert!(boot.starts_with("Usage:"));
    assert!(boot.contains("Boot and machine:"));
    assert!(boot.contains("-machine <name>"));
    assert!(!boot.contains("Devices and networking:"));
    assert!(!boot.contains("Test hooks:"));
    let error = options_generated::help_text(false, Some("test"))
        .expect_err("test topic is not available to the CLI");
    assert!(error.contains("unknown help topic 'test'"), "{error}");
    let error = options_generated::help_text(true, Some("test"))
        .expect_err("CLI help-all has no test section");
    assert!(error.contains("unknown help topic 'test'"), "{error}");
    let inspection =
        options_generated::help_text(true, Some("inspection")).expect("inspection topic");
    assert!(inspection.contains("--print-expanded"));
    let error = options_generated::help_text(false, Some("bogus")).expect_err("unknown help topic");
    assert!(error.contains("bogus"), "{error}");
    let test =
        rhetsim_test::frontend::help_text_for(true, Some("test")).expect("test driver topic help");
    assert!(test.contains("--dump-mem <addr:len>"));
}

#[test]
fn binary_scoped_options_and_help_filter_by_binary() {
    use rhetsim_cli::options_generated;
    let cli = options_generated::help_text(false, None).expect("cli user help");
    assert!(cli.contains("--list-machines"));
    assert!(!cli.contains("--report-json"));
    assert!(!cli.contains("Test frontend:"));

    let test = rhetsim_test::frontend::help_text_for(true, None).expect("test help");
    assert!(test.contains("rhetsim-test run <scenario|manifest>"));
    assert!(test.contains("--report-json <path>"));
    assert!(test.contains("--report-md <path>"));
    assert!(test.contains("--child-stop-marker <domain>:<marker>"));
    assert!(test.contains("Exit codes: 0 pass, 1 fail/runtime, 2 usage, 3 skip/partial"));
    assert!(test.contains("Test frontend:"));
    assert!(!test.contains("Use 'rhetsim --help"));
    assert!(!cli.contains("--report-json"));
    for needle in [
        "--child-stop-marker <domain>:<marker>",
        "--dump-mem <addr:len>",
        "--media-frames <N>",
        "--kpu-perf-report <dir>",
        "--no-init-early-stop",
    ] {
        assert!(test.contains(needle), "test help is missing {needle:?}");
        assert!(!cli.contains(needle), "CLI help leaked {needle:?}");
    }

    let report = args(&["rhetsim", "--report-json", "out.json"]);
    let error = options_generated::validate_args(&report).expect_err("CLI accepted report option");
    assert!(error.contains("--report-json"), "{error}");
    rhetsim_test::frontend::validate_args(&args(&["rhetsim-test", "--report-json", "out.json"]))
        .expect("test binary rejected report option");
    let error =
        options_generated::validate_args(&args(&["rhetsim", "--child-stop-marker", "dpu0:OK"]))
            .expect_err("CLI accepted test-driver flag");
    assert!(error.contains("--child-stop-marker"), "{error}");
    rhetsim_test::frontend::validate_args(&args(&[
        "rhetsim-test",
        "--child-stop-marker",
        "dpu0:OK",
    ]))
    .expect("test binary rejected test flag");

    assert!(rhetsim_test::frontend::is_quick_flag("-machine"));
    assert!(options_generated::is_quick_flag("-machine"));
    assert!(options_generated::version_text_for("rhetsim-test").starts_with("rhetsim-test "));
    assert!(options_generated::version_text().starts_with("rhetsim "));
}

#[test]
fn version_text_carries_version_commit_and_pin() {
    let text = options_generated::version_text();
    assert!(text.starts_with(&format!("rhetsim {}", options_generated::VERSION)));
    assert!(text.contains("build commit: "));
    assert!(text.contains("simulator pin: "));
}

#[test]
fn nographic_keeps_historical_non_interactive_semantics() {
    let parse = |items: &[&str]| rhetsim_cli::cli::args::ParsedArgs::parse(&args(items)).unwrap();
    assert!(rhetsim_cli::interactive_enabled(&parse(&[
        "rhetsim", "m.toml"
    ])));
    assert!(!rhetsim_cli::interactive_enabled(&parse(&[
        "rhetsim", "m.toml", "--batch"
    ])));
    assert!(!rhetsim_cli::interactive_enabled(&parse(&[
        "rhetsim",
        "-machine",
        "virt",
        "-nographic"
    ])));
    assert!(rhetsim_cli::interactive_enabled(&parse(&[
        "rhetsim", "-machine", "virt"
    ])));
}

#[test]
fn run_context_defaults_follow_terminal_and_explicit_flags() {
    let parse = |items: &[&str]| rhetsim_cli::cli::args::ParsedArgs::parse(&args(items)).unwrap();

    let pipe = rhetsim_cli::RunContext::for_run(&parse(&["rhetsim", "run", "demo"]), false, None);
    assert!(pipe.auto_batch);
    assert!(!pipe.auto_monitor);

    let tty = rhetsim_cli::RunContext::for_run(&parse(&["rhetsim", "run", "demo"]), true, None);
    assert!(!tty.auto_batch);
    assert!(tty.auto_monitor);

    let batch = rhetsim_cli::RunContext::for_run(
        &parse(&["rhetsim", "run", "demo", "--batch"]),
        true,
        None,
    );
    assert!(!batch.auto_batch);
    assert!(!batch.auto_monitor);

    let nographic = rhetsim_cli::RunContext::for_run(
        &parse(&["rhetsim", "run", "demo", "-nographic"]),
        false,
        None,
    );
    assert!(!nographic.auto_batch);
    assert!(!nographic.auto_monitor);

    let monitor = rhetsim_cli::RunContext::for_run(
        &parse(&["rhetsim", "run", "demo", "--monitor", "stdio"]),
        false,
        None,
    );
    assert!(!monitor.auto_batch);
    assert!(!monitor.auto_monitor);
}

#[test]
fn unknown_options_are_rejected() {
    let error = options_generated::validate_args(&args(&["rhetsim", "--bogus"]))
        .expect_err("unknown option accepted");
    assert!(error.contains("--bogus"), "{error}");
    let error = options_generated::validate_args(&args(&["rhetsim", "--kernel=Image", "-x"]))
        .expect_err("unknown short option accepted");
    assert!(error.contains("-x"), "{error}");
}

#[test]
fn known_manifest_and_quick_options_are_accepted() {
    for command in [
        &[
            "rhetsim",
            "manifest.toml",
            "--kernel",
            "Image",
            "--initrd",
            "initramfs.cpio",
            "--no-jit",
            "--uart-log",
            "uart.log",
        ][..],
        &[
            "rhetsim",
            "-machine",
            "virt",
            "-cpu",
            "virt",
            "-m",
            "64M",
            "-smp",
            "2",
            "-kernel",
            "Image",
            "-nographic",
            "--time",
            "1000",
        ][..],
    ] {
        options_generated::validate_args(&args(command)).expect("known options rejected");
    }
    rhetsim_test::frontend::validate_args(&args(&[
        "rhetsim-test",
        "--k230-kpu-model",
        "performance",
        "--k230-pipeline-frames",
        "3",
        "--dump-mem-bin",
        "0x14000000:0x1000:/tmp/out.bin",
    ]))
    .expect("test options rejected");
    let error =
        options_generated::validate_args(&args(&["rhetsim", "--k230-pipeline-frames", "3"]))
            .expect_err("CLI accepted test option");
    assert!(error.contains("--k230-pipeline-frames"), "{error}");
}

#[test]
fn quick_detection_comes_from_the_generated_table() {
    for flag in ["-machine", "--machine", "-m", "--memory", "--max-reboots"] {
        assert!(
            options_generated::is_quick_flag(flag),
            "{flag} should select quick mode"
        );
    }
    for flag in ["--steps", "--k230-kpu-model", "--bogus"] {
        assert!(
            !options_generated::is_quick_flag(flag),
            "{flag} should not select quick mode"
        );
    }
}

#[test]
fn parsed_args_detect_quick_mode_anywhere() {
    let parsed = rhetsim_cli::cli::args::ParsedArgs::parse(&args(&[
        "rhetsim",
        "--batch",
        "-machine",
        "virt",
        "--print-manifest",
    ]))
    .expect("parse");
    assert!(parsed.is_quick_mode());

    let manifest =
        rhetsim_cli::cli::args::ParsedArgs::parse(&args(&["rhetsim", "manifest.toml", "--batch"]))
            .expect("parse");
    assert!(!manifest.is_quick_mode());

    let manifest_with_shared_option = rhetsim_cli::cli::args::ParsedArgs::parse(&args(&[
        "rhetsim",
        "manifest.toml",
        "--max-reboots",
        "1",
    ]))
    .expect("parse");
    assert!(!manifest_with_shared_option.is_quick_mode());

    let after_separator = rhetsim_cli::cli::args::ParsedArgs::parse(&args(&[
        "rhetsim",
        "manifest.toml",
        "--",
        "-machine",
    ]))
    .expect("parse");
    assert!(!after_separator.is_quick_mode());
}

#[test]
fn parsed_args_use_first_occurrence_and_aliases() {
    let parsed = rhetsim_cli::cli::args::ParsedArgs::parse(&args(&[
        "rhetsim",
        "manifest.toml",
        "--kernel",
        "first",
        "-kernel",
        "second",
        "--no-jit",
    ]))
    .expect("parse");
    assert_eq!(parsed.str("--kernel").as_deref(), Some("first"));
    assert!(parsed.flag("--no-jit"));
    assert_eq!(
        parsed.positionals().first().map(String::as_str),
        Some("manifest.toml")
    );
}

#[test]
fn parsed_args_support_inline_and_repeatable_values() {
    let parsed = rhetsim_cli::cli::args::ParsedArgs::parse(&args(&[
        "rhetsim",
        "--manifest-out=a.toml",
        "--manifest-out",
        "b.toml",
        "--virtio-blk",
        "disk.raw",
    ]))
    .expect("parse");
    assert_eq!(parsed.str_all("--manifest-out"), vec!["a.toml", "b.toml"]);
    assert_eq!(parsed.str("--manifest-out").as_deref(), Some("a.toml"));
    assert_eq!(parsed.str_last("--manifest-out").as_deref(), Some("b.toml"));
    assert_eq!(parsed.str_all("--virtio-blk"), vec!["disk.raw"]);
}

#[test]
fn child_input_specs_resolve_domains_and_times() {
    let parsed = rhetsim_test::frontend::parse(&args(&[
        "rhetsim-test",
        "--child-uart-input-at",
        "dpu0:1500:/tmp/a:b.txt",
        "--child-uart-input-at=dpu1:2500:/tmp/c.txt",
    ]))
    .expect("parse");
    let children = vec![
        rhetsim_kit::DomainPath::new("dpu0"),
        rhetsim_kit::DomainPath::new("dpu1"),
    ];
    let specs = rhetsim_cli::parse_child_uart_inputs(&parsed, 10_000_000, &children)
        .expect("child input specs");
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0].child, 0);
    assert_eq!(specs[0].at_ticks, 15_000_000);
    assert_eq!(specs[0].path, std::path::PathBuf::from("/tmp/a:b.txt"));
    assert_eq!(specs[1].child, 1);
    assert_eq!(specs[1].at_ticks, 25_000_000);
}

#[test]
fn child_input_specs_reject_bad_specs() {
    let children = vec![rhetsim_kit::DomainPath::new("dpu0")];
    for (spec, needle) in [
        ("dpu0:not-a-number:/tmp/x", "invalid child input delay"),
        ("dpu0:/tmp/x", "want DOMAIN:MS:PATH"),
        ("ghost:100:/tmp/x", "not an active child"),
    ] {
        let parsed =
            rhetsim_test::frontend::parse(&args(&["rhetsim-test", "--child-uart-input-at", spec]))
                .expect("parse");
        let error = rhetsim_cli::parse_child_uart_inputs(&parsed, 10_000_000, &children)
            .expect_err("bad child input accepted");
        assert!(error.contains(needle), "{error}");
    }
}

#[test]
fn child_stop_markers_parse_and_validate() {
    let children = vec![rhetsim_kit::DomainPath::new("dpu0")];
    let parsed = rhetsim_test::frontend::parse(&args(&[
        "rhetsim-test",
        "--child-stop-marker",
        "dpu0:CHILD:OK",
    ]))
    .expect("parse");
    let markers = rhetsim_cli::parse_child_stop_markers(&parsed, &children).expect("markers");
    assert_eq!(markers, vec![(0, b"CHILD:OK".to_vec())]);
    for (spec, needle) in [
        ("dpu0:", "empty marker"),
        ("dpu0", "want DOMAIN:MARKER"),
        ("ghost:MARK", "not an active child"),
    ] {
        let parsed =
            rhetsim_test::frontend::parse(&args(&["rhetsim-test", "--child-stop-marker", spec]))
                .expect("parse");
        let error = rhetsim_cli::parse_child_stop_markers(&parsed, &children)
            .expect_err("bad stop marker accepted");
        assert!(error.contains(needle), "{error}");
    }
}

#[test]
fn slot_action_specs_parse_and_validate() {
    let slots = vec![rhetsim_hotplug::SlotSpec {
        id: "slot0".to_string(),
        template: "virtio".to_string(),
        domain: Some("root".to_string()),
        bdf: Some(rhetsim_hotplug::SlotBdf {
            bus: 1,
            device: 0,
            function: 0,
        }),
        intx: Some(32),
        window: Some(rhetsim_hotplug::SlotWindow {
            base: 0x4000_0000,
            size: 0x40_0000,
        }),
        initial_presence: false,
        initial_power: rhetsim_hotplug::SlotPowerState::Off,
        guest_requests: true,
        quiesce_timeout_steps: None,
    }];
    let parsed = rhetsim_test::frontend::parse(&args(&[
        "rhetsim-test",
        "--slot-action-at",
        "9000:slot0:plug",
        "--slot-action-at",
        "15000:slot0:power-off",
        "--slot-action-at",
        "21000:slot0:power-on",
    ]))
    .expect("parse");
    let actions = rhetsim_cli::boot::hotplug::parse_slot_actions(&parsed, 10_000_000, &slots)
        .expect("slot actions");
    assert_eq!(actions.len(), 3);
    assert_eq!(actions[0].at_ticks, 90_000_000);
    assert_eq!(actions[0].slot, "slot0");
    assert_eq!(actions[0].request_id, 1);
    assert_eq!(actions[1].action, rhetsim_hotplug::SlotAction::PowerOff);
    assert_eq!(actions[2].action, rhetsim_hotplug::SlotAction::PowerOn);

    for (spec, needle) in [
        ("9000:slot0", "want MS:SLOT:ACTION"),
        ("not-a-time:slot0:plug", "invalid delay"),
        ("9000:missing:plug", "unknown slot"),
        ("9000:slot0:bogus", "invalid slot action"),
    ] {
        let parsed =
            rhetsim_test::frontend::parse(&args(&["rhetsim-test", "--slot-action-at", spec]))
                .expect("parse");
        let error = rhetsim_cli::boot::hotplug::parse_slot_actions(&parsed, 10_000_000, &slots)
            .expect_err("bad slot action accepted");
        assert!(error.to_string().contains(needle), "{error}");
    }

    let error = rhetsim_cli::cli::args::ParsedArgs::parse(&args(&[
        "rhetsim",
        "--slot-action-at",
        "9000:slot0:plug",
    ]))
    .expect_err("CLI accepted test-only option");
    assert!(error.contains("--slot-action-at"), "{error}");
}

#[test]
fn marker_matching_requires_a_complete_line() {
    assert!(!rhetsim_cli::boot::platform::tail_has_marker_line(
        b"~ # echo CHILD_OK\r\n",
        b"CHILD_OK"
    ));
    assert!(rhetsim_cli::boot::platform::tail_has_marker_line(
        b"boot\r\nCHILD_OK\r\n",
        b"CHILD_OK"
    ));
    assert!(rhetsim_cli::boot::platform::tail_has_marker_line(
        b"CHILD_OK",
        b"CHILD_OK"
    ));
    assert!(!rhetsim_cli::boot::platform::tail_has_marker_line(
        b"CHILD_O",
        b"CHILD_OK"
    ));
}

#[test]
fn parsed_args_parse_numbers_and_addresses() {
    let parsed = rhetsim_cli::cli::args::ParsedArgs::parse(&args(&[
        "rhetsim",
        "--steps=5",
        "--big-core-addr",
        "0x200000",
        "--kernel-addr",
        "4096",
    ]))
    .expect("parse");
    assert_eq!(parsed.num("--steps", 1), 5);
    assert_eq!(parsed.num("--run-time", 10), 10);
    assert_eq!(parsed.num("--time", 10), 10);
    let alias = rhetsim_cli::cli::args::ParsedArgs::parse(&args(&["rhetsim", "--time", "25"]))
        .expect("parse alias");
    assert_eq!(alias.num("--run-time", 10), 25);
    assert_eq!(alias.num("--time", 10), 25);
    assert!(alias.flag("--run-time"));
    assert!(alias.flag("--time"));
    let canonical =
        rhetsim_cli::cli::args::ParsedArgs::parse(&args(&["rhetsim", "--run-time", "30"]))
            .expect("parse canonical");
    assert_eq!(canonical.num("--time", 10), 30);
    assert_eq!(
        parsed.addr_checked("--big-core-addr", 0).unwrap(),
        0x20_0000
    );
    assert_eq!(parsed.addr_checked("--kernel-addr", 0).unwrap(), 4096);
    assert_eq!(parsed.addr_checked("--dtb-addr", 7).unwrap(), 7);
}

#[test]
fn parsed_numeric_helpers_reject_malformed_values_as_usage() {
    let parsed = rhetsim_cli::cli::args::ParsedArgs::parse(&args(&[
        "rhetsim",
        "--run-time",
        "slow",
        "--steps=1x",
    ]))
    .expect("parse");
    let error = parsed
        .num_checked("--steps", 1)
        .expect_err("bad steps accepted");
    assert_eq!(error.exit_code(), 2);
    assert!(
        error.message().contains("invalid number '1x' for --steps"),
        "{error}"
    );
    let error = parsed
        .opt_num_checked("--run-time")
        .expect_err("bad run-time accepted");
    assert_eq!(error.exit_code(), 2);
    assert!(
        error
            .message()
            .contains("invalid number 'slow' for --run-time"),
        "{error}"
    );
}

#[test]
fn time_budget_resolution_preserves_defaults_aliases_and_modes() {
    use rhetsim_control::ScenarioRunDefaults;

    let parse = |extra: &[&str]| {
        let mut argv = vec!["rhetsim", "manifest.toml"];
        argv.extend_from_slice(extra);
        rhetsim_cli::cli::args::ParsedArgs::parse(&args(&argv)).expect("parse")
    };

    let defaults = parse(&[]);
    let manifest = rhetsim_cli::resolve_time_budget(&defaults, 10_000, 1_000_000, None, false)
        .expect("default manifest budget");
    assert_eq!(manifest.run_time_ns, 10_000);
    assert_eq!(manifest.quantum_ns, 1_000_000);
    assert_eq!(manifest.monitor_time_limit, None);

    let bzimage =
        rhetsim_cli::resolve_time_budget(&defaults, 10_000_000_000, 100_000_000, None, true)
            .expect("default bzImage budget");
    assert_eq!(bzimage.run_time_ns, 10_000_000_000);
    assert_eq!(bzimage.quantum_ns, 100_000_000);
    assert_eq!(bzimage.monitor_time_limit, None);

    assert_eq!(
        rhetsim_cli::default_time_budget(false, false),
        (10_000, 1_000_000)
    );
    assert_eq!(
        rhetsim_cli::default_time_budget(false, true),
        (10_000_000_000, 1_000_000),
        "flat KVM manifests get a 10 s host budget"
    );
    assert_eq!(
        rhetsim_cli::default_time_budget(true, true),
        (10_000_000_000, 100_000_000)
    );

    for flag in ["--run-time", "--time"] {
        let parsed = parse(&[flag, "1234", "--quantum", "56"]);
        let budget = rhetsim_cli::resolve_time_budget(&parsed, 10_000, 1_000_000, None, false)
            .expect("explicit budget");
        assert_eq!(budget.run_time_ns, 1234, "{flag}");
        assert_eq!(budget.quantum_ns, 56, "{flag}");
        assert_eq!(budget.monitor_time_limit, Some(1234), "{flag}");
    }

    let scenario = ScenarioRunDefaults {
        run_time_ns: Some(777),
        quantum_ns: Some(88),
        max_reboots: Some(2),
    };
    let parsed = parse(&["--run-time", "4321"]);
    let budget =
        rhetsim_cli::resolve_time_budget(&parsed, 10_000, 1_000_000, Some(&scenario), false)
            .expect("scenario plus CLI budget");
    assert_eq!(budget.run_time_ns, 4321);
    assert_eq!(budget.quantum_ns, 88);
    assert_eq!(budget.monitor_time_limit, Some(4321));

    let parsed = parse(&["--boot-timeout", "3"]);
    let budget = rhetsim_cli::resolve_time_budget(&parsed, 10_000, 1_000_000, None, true)
        .expect("x86 boot timeout");
    assert_eq!(budget.run_time_ns, 3_000_000_000);
    assert_eq!(budget.monitor_time_limit, Some(3_000_000_000));
}

#[test]
fn time_budget_resolution_rejects_conflicts_and_wrong_mode() {
    let parse = |extra: &[&str]| {
        let mut argv = vec!["rhetsim", "manifest.toml"];
        argv.extend_from_slice(extra);
        rhetsim_cli::cli::args::ParsedArgs::parse(&args(&argv)).expect("parse")
    };
    let conflict = rhetsim_cli::resolve_time_budget(
        &parse(&["--run-time", "10", "--boot-timeout", "1"]),
        10_000,
        1_000_000,
        None,
        true,
    )
    .expect_err("conflict accepted");
    assert_eq!(conflict.exit_code(), 2);
    assert!(
        conflict.message().contains("cannot be combined"),
        "{conflict}"
    );

    let wrong_mode = rhetsim_cli::resolve_time_budget(
        &parse(&["--boot-timeout", "1"]),
        10_000,
        1_000_000,
        None,
        false,
    )
    .expect_err("non-x86 boot-timeout accepted");
    assert_eq!(wrong_mode.exit_code(), 2);
    assert!(
        wrong_mode.message().contains("KVM platform"),
        "{wrong_mode}"
    );

    let invalid = rhetsim_cli::resolve_time_budget(
        &parse(&["--run-time", "later"]),
        10_000,
        1_000_000,
        None,
        false,
    )
    .expect_err("invalid run-time accepted");
    assert_eq!(invalid.exit_code(), 2);

    let zero = rhetsim_cli::resolve_time_budget(
        &parse(&["--quantum", "0"]),
        10_000,
        1_000_000,
        None,
        false,
    )
    .expect_err("zero quantum accepted");
    assert_eq!(zero.exit_code(), 2);
    assert!(zero.message().contains("greater than 0"), "{zero}");
}

#[test]
fn parsed_args_reject_unknown_missing_and_flag_values() {
    let error = rhetsim_cli::cli::args::ParsedArgs::parse(&args(&["rhetsim", "--bogus"]))
        .expect_err("unknown option accepted");
    assert!(error.contains("--bogus"), "{error}");
    let error = rhetsim_cli::cli::args::ParsedArgs::parse(&args(&["rhetsim", "--kernel"]))
        .expect_err("missing value accepted");
    assert!(error.contains("--kernel"), "{error}");
    let error = rhetsim_cli::cli::args::ParsedArgs::parse(&args(&["rhetsim", "--no-jit=true"]))
        .expect_err("flag value accepted");
    assert!(error.contains("--no-jit"), "{error}");
}

#[test]
fn non_divisible_timebase_uses_exact_u128_conversion() {
    // 3.333333 MHz: 1000 ms is exactly 3_333_333 ticks, not 3_333 * 1000.
    assert_eq!(
        rhetsim_cli::timebase::millis_to_ticks(1000, 3_333_333),
        3_333_333
    );
    assert_eq!(rhetsim_cli::timebase::millis_to_ticks(3, 3_333_333), 9_999);
    assert_eq!(
        rhetsim_cli::timebase::millis_to_ticks(1000, 24_000_000),
        24_000_000
    );
    assert_eq!(
        rhetsim_cli::timebase::millis_to_ticks(u64::MAX, u64::MAX),
        u64::MAX
    );
}
