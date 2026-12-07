use std::collections::HashMap;

#[test]
fn the_shipped_config_loads() {
    let config = genvm_common::load_config(
        HashMap::new(),
        concat!(env!("CARGO_MANIFEST_DIR"), "/install/config/genvm.yaml"),
    )
    .unwrap();
    serde_json::from_value::<genvm::config::Config>(config).unwrap();
}
