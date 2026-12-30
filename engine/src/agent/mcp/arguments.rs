//! Reading the arguments of a tool call. One that is not the tool's own is refused, above all a
//! room.

use serde_json::{Map, Value};

use crate::agent::proto;
use crate::agent::retry::RetryKey;

/// Refuses arguments that are not the tool's own: above all a room, which no tool
/// takes.
pub(super) fn only(arguments: &Map<String, Value>, known: &[&str]) -> Result<(), String> {
    match arguments
        .keys()
        .find(|name| !known.contains(&name.as_str()))
    {
        None => Ok(()),
        Some(name) => Err(format!(
            "unknown argument \"{}\": this tool takes {}. The room is fixed when this \
             server is started and cannot be chosen by a call.",
            proto::clean_line(name, 64),
            if known.is_empty() {
                "none".to_owned()
            } else {
                known.join(", ")
            }
        )),
    }
}

/// The argument `name` of a call, an event's id, if it is given.
pub(super) fn optional_event<'a>(
    arguments: &'a Map<String, Value>,
    name: &str,
) -> Result<Option<&'a str>, String> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id)) if proto::check_event(name, id).is_ok() => Ok(Some(id)),
        Some(_) => Err(format!(
            "\"{name}\" must be an event id (a string that begins with $)"
        )),
    }
}

/// The argument `event_id` of a call to `tool`, which needs it.
pub(super) fn event<'a>(arguments: &'a Map<String, Value>, tool: &str) -> Result<&'a str, String> {
    optional_event(arguments, "event_id")?
        .ok_or_else(|| format!("{tool} needs \"event_id\" (a string)"))
}

/// The argument `retry_key` of a call that sends something, if it is given.
pub(super) fn retry_key(arguments: &Map<String, Value>) -> Result<Option<RetryKey>, String> {
    const NAME: &str = "retry_key";
    match arguments.get(NAME) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(key)) => match RetryKey::parse(NAME, key) {
            Ok(key) => Ok(Some(key)),
            Err(refusal) => Err(refusal.message),
        },
        Some(_) => Err(format!("\"{NAME}\" must be a string")),
    }
}
