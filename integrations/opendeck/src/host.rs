//! Minimal OpenAction WebSocket adapter, checked against OpenDeck v2.14.2.
//! In that version the Neo controller is "Infobar", not Elgato SDK 3's "Neo".
use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

pub const PLUGIN: &str = "org.furumi.opendeck.sdPlugin";
pub const CELL: &str = "org.furumi.opendeck.cell";
pub const INFOBAR: &str = "org.furumi.opendeck.infobar";
pub const PROFILE_INSPECTOR: &str = "plugins/org.furumi.opendeck.sdPlugin/property-inspector.html";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instance {
    pub context: String,
    pub device: String,
    pub slot: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct Event {
    pub event: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub device: String,
    #[serde(default)]
    pub payload: Value,
}

impl Event {
    pub fn instance(&self) -> Option<Instance> {
        if self.payload["isInMultiAction"].as_bool() == Some(true) {
            return None;
        }
        let controller = self.payload["controller"].as_str()?;
        let slot = match (self.action.as_str(), controller) {
            (CELL, "Keypad") => {
                let row = self.payload["coordinates"]["row"].as_u64()?;
                let column = self.payload["coordinates"]["column"].as_u64()?;
                if row > 1 || column > 3 {
                    return None;
                }
                Some((row * 4 + column) as usize)
            }
            (INFOBAR, "Infobar") => None,
            _ => return None,
        };
        if self.context.is_empty() || self.device.is_empty() {
            return None;
        }
        Some(Instance {
            context: self.context.clone(),
            device: self.device.clone(),
            slot,
        })
    }
}

pub fn image(context: &str, image: String) -> Value {
    json!({"event":"setImage","context":context,"payload":{"image":image,"target":0}})
}

pub fn registration(args: &[String]) -> Result<(u16, Value)> {
    let flag = |name: &str| -> Result<String> {
        let index = args
            .iter()
            .position(|a| a.eq_ignore_ascii_case(name))
            .with_context(|| format!("missing OpenDeck launch argument {name}"))?;
        args.get(index + 1)
            .cloned()
            .context("missing argument value")
    };
    let port = flag("-port")?.parse()?;
    let event = flag("-registerEvent")?;
    let uuid = flag("-pluginUUID")?;
    if event != "registerPlugin" || uuid != PLUGIN {
        bail!("unexpected OpenDeck plugin registration");
    }
    Ok((port, json!({"event":event,"uuid":uuid})))
}

/// Profile format is OpenDeck's own JSON (not an Elgato .streamDeckProfile).
/// Generate it offline; never mutate a profile underneath a running host.
pub fn profile(device: &str) -> Result<Value> {
    if !device.starts_with("sd-")
        || !device
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        bail!("expected a Stream Deck device ID such as sd-SERIAL");
    }
    let manifest: Value = serde_json::from_str(include_str!("../assets/manifest.json"))?;
    let instance = |slot: usize, infobar: bool| {
        let mut action = manifest["Actions"][usize::from(infobar)].clone();
        action["plugin"] = PLUGIN.into();
        action["PropertyInspectorPath"] = PROFILE_INSPECTOR.into();
        let icon = format!("plugins/{PLUGIN}/icon.svg");
        action["Icon"] = icon.clone().into();
        action["States"][0]["Image"] = icon.clone().into();
        let controller = if infobar { "Infobar" } else { "Keypad" };
        json!({"action":action,"context":format!("{controller}.{slot}.0"),"states":[{"Image":icon,"ShowTitle":false}],"current_state":0,"settings":{},"children":null})
    };
    let mut keys: Vec<Value> = (0..8).map(|slot| instance(slot, false)).collect();
    keys.extend([Value::Null, Value::Null]);
    Ok(json!({"id":"Furumi","keys":keys,"sliders":[],"infobars":[instance(0,true)]}))
}

pub type Instances = BTreeMap<String, Instance>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opendeck_manifest_matches_plugin_package_version() {
        let manifest: Value =
            serde_json::from_str(include_str!("../assets/manifest.json")).unwrap();
        assert_eq!(manifest["Version"], env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn parses_actual_opendeck_2142_infobar_event_and_emits_set_image() {
        let event:Event=serde_json::from_value(json!({"event":"willAppear","action":INFOBAR,"context":"sd-TEST.Furumi.Infobar.0.0","device":"sd-TEST","payload":{"settings":{},"coordinates":{"row":0,"column":0},"controller":"Infobar","state":0,"isInMultiAction":false}})).unwrap();
        let instance = event.instance().unwrap();
        assert_eq!(instance.slot, None);
        let out = image(&instance.context, "data:image/png;base64,abc".into());
        assert_eq!(out["context"], event.context);
        assert_eq!(out["event"], "setImage");
    }
    #[test]
    fn profile_contains_eight_cells_and_the_correct_infobar_controller() {
        let p = profile("sd-TEST").unwrap();
        assert_eq!(
            p["keys"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|v| !v.is_null())
                .count(),
            8
        );
        assert_eq!(p["infobars"][0]["action"]["Controllers"][0], "Infobar");
        assert!(profile("../../other").is_err());
    }
}
