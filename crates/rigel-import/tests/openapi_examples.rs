//! OpenAPI responses become saved examples (what `rigel mock` serves).

use rigel_import::Importer;
use rigel_import::openapi::OpenApiImporter;
use rigel_model::{Collection, Example, Request};

const SPEC: &str = r##"
openapi: 3.0.3
info: {title: Shop, version: "1"}
servers: [{url: "https://api.shop.test/v1"}]
paths:
  /pets:
    get:
      operationId: listPets
      responses:
        "500":
          description: boom
        "200":
          description: ok
          headers:
            X-Total: {schema: {type: integer}, example: 2}
          content:
            application/json:
              example: [{id: 1, name: Rex}]
    post:
      operationId: createPet
      requestBody:
        content:
          application/json:
            schema: {$ref: "#/components/schemas/Pet"}
      responses:
        "201":
          description: created
          content:
            application/json:
              schema: {$ref: "#/components/schemas/Pet"}
        4XX:
          description: bad
          content:
            application/problem+json:
              examples:
                missing: {$ref: "#/components/examples/Missing"}
                taken:
                  value: {title: name taken}
  /pets/{id}:
    get:
      operationId: getPet
      responses:
        default:
          description: whatever
          content:
            text/plain:
              schema: {type: string, example: hello}
    delete:
      operationId: deletePet
      responses:
        "204": {description: gone}
components:
  examples:
    Missing:
      summary: a required field is missing
      value: {title: name is required, status: 400}
  schemas:
    Pet:
      type: object
      required: [name]
      properties:
        id: {type: integer, readOnly: true, minimum: 1}
        name: {type: string}
        secret: {type: string, writeOnly: true}
        tags: {type: array, items: {type: string, format: uuid}}
"##;

fn import(text: &str) -> Collection {
    OpenApiImporter.import(text).unwrap().collection
}

fn req(c: &Collection, name: &str) -> Request {
    c.flatten()
        .into_iter()
        .find(|(_, r)| r.request.name == name)
        .unwrap_or_else(|| panic!("no request {name}"))
        .1
        .request
        .clone()
}

fn names(r: &Request) -> Vec<(&str, u16)> {
    r.examples
        .iter()
        .map(|e: &Example| (e.name.as_str(), e.status))
        .collect()
}

#[test]
fn media_type_example_and_headers() {
    let c = import(SPEC);
    let r = req(&c, "listPets");
    // Success first, even though 500 is declared first.
    assert_eq!(names(&r), vec![("200", 200), ("500", 500)]);
    let ok = &r.examples[0];
    assert_eq!(ok.content_type.as_deref(), Some("application/json"));
    let v: serde_json::Value = serde_json::from_str(&ok.body).unwrap();
    assert_eq!(v, serde_json::json!([{"id": 1, "name": "Rex"}]));
    assert_eq!(ok.headers.len(), 1);
    assert_eq!(ok.headers[0].key, "X-Total");
    assert_eq!(ok.headers[0].value, "2");
    // A response without content is an empty example.
    assert!(r.examples[1].body.is_empty());
    assert_eq!(r.examples[1].content_type, None);
}

#[test]
fn named_examples_follow_refs() {
    let c = import(SPEC);
    let r = req(&c, "createPet");
    assert_eq!(
        names(&r),
        vec![("201", 201), ("400 missing", 400), ("400 taken", 400)]
    );
    let missing: serde_json::Value = serde_json::from_str(&r.examples[1].body).unwrap();
    assert_eq!(missing["title"], "name is required");
    assert_eq!(
        r.examples[1].content_type.as_deref(),
        Some("application/problem+json")
    );
    let taken: serde_json::Value = serde_json::from_str(&r.examples[2].body).unwrap();
    assert_eq!(taken["title"], "name taken");
}

#[test]
fn schema_generated_bodies_are_deterministic() {
    let a = import(SPEC);
    let b = import(SPEC);
    let ra = req(&a, "createPet");
    assert_eq!(ra.examples, req(&b, "createPet").examples);
    let v: serde_json::Value = serde_json::from_str(&ra.examples[0].body).unwrap();
    // Response bodies keep readOnly fields and drop writeOnly ones; required first.
    assert_eq!(
        v,
        serde_json::json!({
            "name": "string",
            "id": 1,
            "tags": ["00000000-0000-0000-0000-000000000000"],
        })
    );
    // The request body is the mirror image: no readOnly id, writeOnly secret kept.
    let rigel_model::Body::Json { text } = &ra.body else {
        panic!("json body")
    };
    let body: serde_json::Value = serde_json::from_str(text).unwrap();
    assert!(body.get("id").is_none());
    assert_eq!(body["secret"], "string");
}

#[test]
fn default_only_and_no_content() {
    let c = import(SPEC);
    let get = req(&c, "getPet");
    assert_eq!(names(&get), vec![("200", 200)]);
    assert_eq!(get.examples[0].body, "hello");
    assert_eq!(get.examples[0].content_type.as_deref(), Some("text/plain"));
    let del = req(&c, "deletePet");
    assert_eq!(names(&del), vec![("204", 204)]);
    assert!(del.examples[0].body.is_empty());
}

#[test]
fn swagger2_response_examples() {
    let spec = r##"{
      "swagger": "2.0",
      "info": {"title": "S", "version": "1"},
      "host": "x.test",
      "produces": ["application/json"],
      "paths": {"/a": {"get": {"operationId": "a", "responses": {
        "200": {"description": "ok", "examples": {"application/json": {"hi": 1}}},
        "404": {"description": "nf", "schema": {"$ref": "#/definitions/Err"}}
      }}}},
      "definitions": {"Err": {"type": "object", "properties": {"code": {"type": "integer", "minimum": 4}}}}
    }"##;
    let c = import(spec);
    let r = req(&c, "a");
    assert_eq!(names(&r), vec![("200", 200), ("404", 404)]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&r.examples[0].body).unwrap(),
        serde_json::json!({"hi": 1})
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&r.examples[1].body).unwrap(),
        serde_json::json!({"code": 4})
    );
    assert_eq!(
        r.examples[1].content_type.as_deref(),
        Some("application/json")
    );
}
