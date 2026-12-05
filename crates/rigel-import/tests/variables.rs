//! ADR 0030: imported collection variables and globals go into every environment (the
//! environment's own value wins); with no environment a `local` one holds them.

fn values(c: &rigel_model::Collection, env: &str) -> Vec<(String, String)> {
    c.environment(env)
        .unwrap()
        .variables
        .iter()
        .map(|v| (v.key.clone(), v.value.clone()))
        .collect()
}

#[test]
fn postman_collection_variables_go_into_local() {
    let input = r#"{"info":{"name":"Shop","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
      "variable":[{"key":"base_url","value":"https://api"},{"key":"tenant","value":"acme"}],
      "item":[{"name":"Get","request":{"method":"GET","url":"{{base_url}}/x"}}]}"#;
    let imp = rigel_import::import(input, None).unwrap();
    assert!(imp.collection.meta.variables.is_empty());
    assert_eq!(imp.collection.environments.len(), 1);
    assert_eq!(
        values(&imp.collection, "local"),
        [
            ("base_url".into(), "https://api".into()),
            ("tenant".into(), "acme".into())
        ]
    );
}

#[test]
fn insomnia_variables_fill_every_environment_and_the_environment_wins() {
    let input = r#"{"_type":"export","__export_format":4,"resources":[
      {"_id":"wrk_1","_type":"workspace","name":"Shop"},
      {"_id":"env_base","_type":"environment","parentId":"wrk_1","name":"Base","data":{"base_url":"https://default","tenant":"acme"}},
      {"_id":"env_dev","_type":"environment","parentId":"env_base","name":"dev","data":{"base_url":"https://dev"}},
      {"_id":"env_prod","_type":"environment","parentId":"env_base","name":"prod","data":{"base_url":"https://prod"}},
      {"_id":"req_1","_type":"request","parentId":"wrk_1","name":"Get","method":"GET","url":"{{ _.base_url }}/x"}]}"#;
    let imp = rigel_import::import(input, Some("insomnia")).unwrap();
    let c = &imp.collection;
    assert!(c.meta.variables.is_empty());
    for (env, url) in [("dev", "https://dev"), ("prod", "https://prod")] {
        let got = values(c, env);
        assert!(
            got.contains(&("base_url".into(), url.into())),
            "{env}: {got:?}"
        );
        assert!(
            got.contains(&("tenant".into(), "acme".into())),
            "{env}: {got:?}"
        );
    }
}
