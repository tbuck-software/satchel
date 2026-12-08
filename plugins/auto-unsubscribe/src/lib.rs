use exports::satchel::plugin::plugin::Guest;

wit_bindgen::generate!({
    path: "../../plugin-sdk/wit",
    world: "satchel-plugin",
});

struct AutoUnsubscribePlugin;

impl Guest for AutoUnsubscribePlugin {
    fn run_command(command_id: String, payload: String) -> Result<String, String> {
        match command_id.as_str() {
            "handle-event" => Ok(format!("unsubscribe event={payload}")),
            other => Err(format!("command not implemented: {other}")),
        }
    }
}

export!(AutoUnsubscribePlugin);
