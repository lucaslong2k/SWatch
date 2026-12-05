use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::utils::api_response::AppError;

pub const JSON_SCHEMA_VERSION: &str = "1.0";

fn to_value<T: Serialize + ?Sized>(payload: &T) -> Result<Value, AppError> {
    serde_json::to_value(payload).map_err(|e| AppError::Internal(e.to_string()))
}

fn finalize(value: Value) -> Result<String, AppError> {
    let wrapped = match value {
        Value::Object(mut map) => {
            map.insert(
                "schema_version".to_string(),
                Value::String(JSON_SCHEMA_VERSION.to_string()),
            );
            Value::Object(map)
        }
        other => json!({ "schema_version": JSON_SCHEMA_VERSION, "data": other }),
    };
    serde_json::to_string_pretty(&wrapped)
        .map(|s| format!("{s}\n"))
        .map_err(|e| AppError::Internal(e.to_string()))
}

pub fn render_json<T: Serialize + ?Sized>(payload: &T) -> Result<String, AppError> {
    finalize(to_value(payload)?)
}

pub fn render_json_list<T: Serialize>(key: &str, items: &[T]) -> Result<String, AppError> {
    let mut map = Map::new();
    map.insert(key.to_string(), to_value(items)?);
    finalize(Value::Object(map))
}
