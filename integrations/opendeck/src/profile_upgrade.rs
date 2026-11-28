//! OpenDeck 2.14.2 saves the inspector path on each action in the profile.
//! Upgrade an explicitly selected, offline profile from the first plugin release.
use std::fs;
use std::io::Write as _;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::host::{CELL, INFOBAR, PLUGIN, PROFILE_INSPECTOR};

fn upgrade_instance(instance: &mut Value) -> usize {
    let mut changed = 0;
    if let Some(action) = instance.get_mut("action").and_then(Value::as_object_mut)
        && action.get("plugin").and_then(Value::as_str) == Some(PLUGIN)
        && matches!(
            action
                .get("uuid")
                .or_else(|| action.get("UUID"))
                .and_then(Value::as_str),
            Some(CELL | INFOBAR)
        )
    {
        // Loaded profiles use snake_case; profiles exported by the Furumi
        // generator can still contain the original manifest spelling.
        let field = if action.contains_key("PropertyInspectorPath") {
            "PropertyInspectorPath"
        } else {
            "property_inspector"
        };
        if action.get(field).and_then(Value::as_str) != Some(PROFILE_INSPECTOR) {
            action.insert(field.into(), PROFILE_INSPECTOR.into());
            changed = 1;
        }
    }
    if let Some(children) = instance.get_mut("children").and_then(Value::as_array_mut) {
        changed += children.iter_mut().map(upgrade_instance).sum::<usize>();
    }
    changed
}

pub(super) fn upgrade(path: &Path) -> Result<()> {
    let path = fs::canonicalize(path).context("OpenDeck profile not found")?;
    let original = fs::read(&path)?;
    let json = original.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&original);
    let mut profile: Value = serde_json::from_slice(json).context("invalid profile JSON")?;
    ensure!(
        profile["keys"].is_array(),
        "expected an OpenDeck profile with a keys array"
    );
    let mut changed = 0;
    for field in ["keys", "sliders", "infobars"] {
        if let Some(instances) = profile.get_mut(field).and_then(Value::as_array_mut) {
            changed += instances.iter_mut().map(upgrade_instance).sum::<usize>();
        }
    }
    if changed == 0 {
        println!("No Furumi actions need a settings update.");
        return Ok(());
    }
    let directory = path.parent().context("profile has no parent directory")?;
    let mut replacement = tempfile::NamedTempFile::new_in(directory)?;
    fs::set_permissions(replacement.path(), fs::metadata(&path)?.permissions())?;
    serde_json::to_writer_pretty(&mut replacement, &profile)?;
    replacement.write_all(b"\n")?;
    replacement.as_file().sync_all()?;

    let mut backup = tempfile::Builder::new()
        .prefix("furumi-profile-")
        .suffix(".bak")
        .tempfile_in(directory)?;
    backup.write_all(&original)?;
    backup.as_file().sync_all()?;
    ensure!(
        fs::read(&path)? == original,
        "profile changed during upgrade; close OpenDeck and retry"
    );
    let (_, backup_path) = backup.keep()?;
    replacement.persist(&path)?;
    println!(
        "Updated {changed} Furumi actions. Original profile saved to {}",
        backup_path.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn upgrades_only_furumi_inspector_fields_and_keeps_one_original_on_retry() {
        let other = json!({"action":{"plugin":"other","uuid":"other.cell","property_inspector":"custom.html"}});
        let settings = json!({"my_saved_title": "keep me"});
        let mut profile = json!({
            "keys":[null,{"action":{"plugin":PLUGIN,"uuid":CELL,"property_inspector":""},"settings":settings},other],
            "infobars":[{"action":{"plugin":PLUGIN,"UUID":INFOBAR,"PropertyInspectorPath":""}}],
            "sliders":[], "extra":"keep"
        });
        let original = serde_json::to_vec(&profile).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Personal.json");
        fs::write(&path, &original).unwrap();
        upgrade(&path).unwrap();
        profile["keys"][1]["action"]["property_inspector"] = PROFILE_INSPECTOR.into();
        profile["infobars"][0]["action"]["PropertyInspectorPath"] = PROFILE_INSPECTOR.into();
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap(),
            profile
        );
        upgrade(&path).unwrap();
        let backups: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "bak"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(backups[0].path()).unwrap(), original);
    }
}
