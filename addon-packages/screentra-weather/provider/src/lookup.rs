//! Place search for the weather widget's location picker (was the core's `/api/weather/lookup`,
//! moved in Phase 3).  Upstream: OpenStreetMap Nominatim through the declared `nominatim` channel.

use crate::{soft_error, Host};
use serde_json::{json, Value};

pub fn candidates(query: &str) -> Vec<String> {
    let mut candidates = vec![query.to_string()];
    if !query.contains(',') {
        let parts: Vec<&str> = query.split_whitespace().collect();
        if parts.len() > 1 {
            let place = parts[..parts.len() - 1].join(" ");
            let region = parts[parts.len() - 1];
            if !place.is_empty() && !region.is_empty() {
                candidates.push(format!("{}, {}", place, region));
            }
        }
    }
    candidates
}

pub fn normalise(body: &Value, candidate: &str) -> Vec<Value> {
    body.as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|item| {
            let address = item.get("address").cloned().unwrap_or_default();
            json!({
                "name": item.get("name").or_else(|| item.get("display_name")).and_then(|v| v.as_str()).unwrap_or(candidate),
                "latitude": item.get("lat").and_then(|v| v.as_str()).and_then(|v| v.parse::<f64>().ok()),
                "longitude": item.get("lon").and_then(|v| v.as_str()).and_then(|v| v.parse::<f64>().ok()),
                "country": address.get("country").and_then(|v| v.as_str()).unwrap_or(""),
                "admin1": address.get("state").and_then(|v| v.as_str()).unwrap_or(""),
                "timezone": ""
            })
        })
        .collect()
}

pub fn lookup<H: Host>(host: &mut H, params: &Value) -> Value {
    let Some(query) = params.get("q").and_then(Value::as_str).map(str::trim).filter(|q| !q.is_empty() && q.len() <= 100) else {
        return json!({ "$error": "bad_params" });
    };
    let count = params.get("count").and_then(Value::as_str).and_then(|s| s.parse::<u8>().ok()).unwrap_or(5).clamp(1, 10);
    let mut failed = false;
    for candidate in candidates(query) {
        match host.fetch("nominatim", json!({ "q": candidate, "limit": count.to_string() })) {
            Some(body) => {
                let results = normalise(&body, &candidate);
                if !results.is_empty() {
                    return json!({ "results": results });
                }
            }
            None => failed = true,
        }
    }
    if failed {
        return soft_error("lookup_unavailable");
    }
    json!({ "results": [] })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn candidate_rewrites_match_the_core() {
        assert_eq!(candidates("Toronto ON"), vec!["Toronto ON", "Toronto, ON"]);
        assert_eq!(candidates("New York NY"), vec!["New York NY", "New York, NY"]);
        assert_eq!(candidates("Paris, FR"), vec!["Paris, FR"]);
        assert_eq!(candidates("Paris"), vec!["Paris"]);
    }
    #[test]
    fn nominatim_rows_are_normalised() {
        let body = json!([
            {"name": "Denver", "lat": "39.7392", "lon": "-104.9903", "address": {"country": "United States", "state": "Colorado"}},
            {"display_name": "Somewhere", "lat": "x"},
            {}
        ]);
        let rows = normalise(&body, "cand");
        assert_eq!(rows[0], json!({"name":"Denver","latitude":39.7392,"longitude":-104.9903,"country":"United States","admin1":"Colorado","timezone":""}));
        assert_eq!(rows[1]["name"], "Somewhere");
        assert_eq!(rows[1]["latitude"], Value::Null);
        assert_eq!(rows[2]["name"], "cand");
    }
}
