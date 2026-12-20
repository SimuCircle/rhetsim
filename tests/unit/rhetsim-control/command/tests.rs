use rhetsim_control::command::*;
use rhetsim_control::session::Session;

struct DevCommand;

impl TypedCommand for DevCommand {
    type Args = ();
    type Output = &'static str;

    fn name(&self) -> &'static str {
        "dev-only"
    }

    fn audience(&self) -> Audience {
        Audience::Dev
    }

    fn class(&self) -> CommandClass {
        CommandClass::Query
    }

    fn run(&self, _session: &mut Session, _args: ()) -> Result<Self::Output, CommandError> {
        Ok("ok")
    }
}

#[test]
fn registry_rejects_duplicates_and_lists_names() {
    let mut registry = CommandRegistry::new();
    registry.register(DevCommand).unwrap();
    assert!(registry.register(DevCommand).is_err());
    assert_eq!(registry.names(), vec!["dev-only"]);
}
