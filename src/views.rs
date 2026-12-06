use crate::{AppState, config::Config};
use anyhow::Result;
use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};
use minijinja::{Environment, Value};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use std::str::FromStr;

pub fn rupiah(v: Value) -> String {
    let s = v.to_string();
    let n = Decimal::from_str(&s)
        .unwrap_or_default()
        .round()
        .to_i128()
        .unwrap_or(0);
    let digits = n.unsigned_abs().to_string();
    let len = digits.len();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    format!("Rp {}{out}", if n < 0 { "-" } else { "" })
}
pub fn format_date(s: &str, format: &str) -> String {
    let dt = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f"))
        .or_else(|_| {
            NaiveDate::parse_from_str(s, "%Y-%m-%d").map(|d| d.and_hms_opt(0, 0, 0).unwrap())
        });
    let Ok(dt) = dt else { return s.to_owned() };
    dt.format(format).to_string()
}
pub fn environment(config: &Config) -> Result<Environment<'static>> {
    let mut env = Environment::new();
    env.set_loader(minijinja::path_loader("templates"));
    env.set_unknown_method_callback(minijinja_contrib::pycompat::unknown_method_callback);
    env.add_global("root_path", config.root_path.clone());
    env.add_filter("striptags", |s: String| {
        crate::messaging::plain(&s, usize::MAX)
    });
    env.add_filter("rupiah", rupiah);
    env.add_filter("format_rupiah", rupiah);
    env.add_function("format_rupiah", rupiah);
    env.add_function("rupiah", rupiah);
    env.add_filter("strftime", |s: String, f: String| format_date(&s, &f));
    env.add_filter("isoformat", |s: String| s);
    let root = config.root_path.clone();
    env.add_function("url_path", move |s: String| format!("{root}{s}"));
    Ok(env)
}
// Enrich JSON dates with day/month/year used by the calendar template.
fn template_value(value: &serde_json::Value) -> Value {
    match value {
        serde_json::Value::Null => Value::from(()),
        serde_json::Value::Bool(b) => Value::from(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::from(i)
            } else if let Some(i) = n.as_u64() {
                Value::from(i)
            } else {
                Value::from(n.to_string())
            }
        }
        serde_json::Value::String(s) => Value::from(s.clone()),
        serde_json::Value::Array(a) => a.iter().map(template_value).collect(),
        serde_json::Value::Object(o) => o
            .iter()
            .map(|(k, v)| (k.clone(), template_value(v)))
            .collect(),
    }
}
pub fn render(
    state: &AppState,
    template: &str,
    mut context: serde_json::Value,
    path: &str,
    query: &serde_json::Value,
) -> Result<String> {
    context["root_path"] = serde_json::json!(state.config.root_path);
    context["request"] = serde_json::json!({"scope":{"root_path":state.config.root_path},"url":{"path":path},"query_params":query});
    Ok(state
        .templates
        .get_template(template)?
        .render(template_value(&context))?)
}
pub fn date_parts(s: &str) -> serde_json::Value {
    let dt = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
        });
    dt.map(|d|serde_json::json!({"day":d.day(),"month":d.month(),"year":d.year(),"hour":d.hour(),"minute":d.minute()})).unwrap_or_default()
}
