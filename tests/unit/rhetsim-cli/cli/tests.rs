use rhetsim_cli::cli::*;

#[test]
fn cli_error_exit_codes_are_stable() {
    assert_eq!(CliError::usage("bad flag").exit_code(), 2);
    assert_eq!(CliError::runtime("boot failed").exit_code(), 1);
    assert_eq!(CliError::usage("bad flag").message(), "bad flag");
    assert_eq!(CliError::runtime("boot failed").message(), "boot failed");
    assert_eq!(CliError::from("io failure").exit_code(), 1);
    assert_eq!(usage_error("missing path").exit_code(), 2);
    assert_eq!(runtime_error("read failed").exit_code(), 1);
    assert_eq!(skip_error("not replayable").exit_code(), 3);
    assert_eq!(EXIT_SKIP_PARTIAL, 3);
    assert_eq!(Binary::Cli.key(), "rhetsim");
    assert_eq!(Binary::Test.key(), "rhetsim-test");
    assert!(!Binary::Cli.includes_dev_help_by_default());
    assert!(Binary::Test.includes_dev_help_by_default());
}
