//! Print the tool specs and the default config as JSON, to compare them with the Python Freehand (see AGENTS.md).
fn main() {
    let specs = freehand::runtime::agent::tool_specs("root", true);
    let headless = freehand::runtime::agent::tool_specs("root", false);
    let cfg = serde_json::Value::Object(freehand::runtime::agent::default_config());
    let ask = freehand::questions::spec();
    let all = serde_json::json!({"tools": specs, "headless_tools": headless, "config": cfg, "user_input": ask});
    println!("{all}");
}
