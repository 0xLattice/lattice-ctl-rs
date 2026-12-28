//! `lattice config set`: keys of the operator fragment as a merge patch.
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value};

/// `a.b=value` sets a member: the value is JSON where it reads as JSON, and
/// text otherwise.
pub fn setting(assignments: &[String]) -> Result<Value> {
    let mut patch = Map::new();
    for assignment in assignments {
        let (path, text) = assignment
            .split_once('=')
            .with_context(|| format!("{assignment}: write key=value, e.g. minRelayFee=5"))?;
        let value = serde_json::from_str(text).unwrap_or_else(|_| text.into());
        set(&mut patch, path, value)?;
    }
    Ok(patch.into())
}
pub fn unsetting(paths: &[String]) -> Result<Value> {
    let mut patch = Map::new();
    for path in paths {
        set(&mut patch, path, Value::Null)?;
    }
    Ok(patch.into())
}
fn set(patch: &mut Map<String, Value>, path: &str, value: Value) -> Result<()> {
    let mut keys: Vec<_> = path.split('.').collect();
    ensure!(
        keys.iter().all(|key| !key.is_empty()),
        "{path:?} is not a key"
    );
    let last = keys.pop().unwrap_or_default();
    let mut at = patch;
    for key in keys {
        let inner = at.entry(key).or_insert_with(|| Map::new().into());
        if !inner.is_object() {
            *inner = Map::new().into();
        }
        at = inner.as_object_mut().context("not an object")?;
    }
    at.insert(last.into(), value);
    Ok(())
}
/// RFC 7396.
pub fn merge(object: &mut Map<String, Value>, patch: &Map<String, Value>) {
    for (key, value) in patch {
        match value {
            Value::Null => {
                object.remove(key);
            }
            Value::Object(patch) => {
                let inner = object.entry(key).or_insert(Value::Null);
                if !inner.is_object() {
                    *inner = Map::new().into();
                }
                if let Value::Object(inner) = inner {
                    merge(inner, patch);
                }
            }
            value => {
                object.insert(key.clone(), value.clone());
            }
        }
    }
}
/// The member `a.b` names.
pub fn member<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(value, |value, key| value.get(key))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn assignments_change_only_what_they_name() {
        let mut object = json!({"peers":{"Nexus":["a"],"Nexus/B":["b"]},"state":"all"});
        let object = object.as_object_mut().unwrap();
        let words = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        let set = setting(&words(&[
            "minRelayFee=5",
            "finalityWindows.Nexus/A=3",
            "state=tip",
            "publicReadURL=https://a.example/?no=1",
        ]))
        .unwrap();
        merge(object, set.as_object().unwrap());
        let unset = unsetting(&words(&["peers.Nexus", "absent.key"])).unwrap();
        merge(object, unset.as_object().unwrap());
        assert_eq!(object["peers"], json!({"Nexus/B":["b"]}));
        assert_eq!(object["minRelayFee"], 5);
        assert_eq!(object["finalityWindows"], json!({"Nexus/A":3}));
        assert_eq!(object["state"], "tip");
        assert_eq!(object["publicReadURL"], "https://a.example/?no=1");
        for wrong in ["novalue", "=1", "a..b=1"] {
            assert!(setting(&words(&[wrong])).is_err(), "{wrong}");
        }
    }
}
