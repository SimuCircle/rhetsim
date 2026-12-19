use rhetsim_core::error::OmniResult;
use rhetsim_core::unit::{Unit, UnitCaps, UnitId};
use rhetsim_kit::catalog::*;
use rhetsim_kit::class::ComponentClass;
use rhetsim_kit::class::ComponentError;
use rhetsim_kit::class::{ComponentCategory, ComponentRole, ComponentSource};
use rhetsim_kit::context::ComponentBuildCtx;

struct Dummy {
    id: UnitId,
}

impl Unit for Dummy {
    fn id(&self) -> &UnitId {
        &self.id
    }
    fn kind(&self) -> &'static str {
        "dummy"
    }
    fn caps(&self) -> UnitCaps {
        UnitCaps::empty()
    }
}

#[derive(Debug, serde::Deserialize, rhetsim_kit::ComponentConfig)]
#[allow(dead_code)]
struct WithSchema {
    #[serde(default)]
    count: u32,
}

fn dummy_class(kind: &str) -> ComponentClass {
    ComponentClass::builder(kind, ComponentCategory::Misc)
        .roles(&[ComponentRole::MmioDevice])
        .unit_factory(|ctx: &ComponentBuildCtx<'_>| -> OmniResult<Box<dyn Unit>> {
            Ok(Box::new(Dummy { id: ctx.id.clone() }))
        })
        .build()
        .expect("dummy class")
}

#[test]
fn catalog_sorts_kinds_and_rejects_duplicates() {
    let mut catalog = ComponentCatalog::new();
    catalog.insert(dummy_class("b")).unwrap();
    catalog.insert(dummy_class("a")).unwrap();
    assert_eq!(catalog.known_kinds(), vec!["a", "b"]);
    let err = catalog.insert(dummy_class("a")).unwrap_err();
    assert!(matches!(err, ComponentError::DuplicateKind(kind) if kind == "a"));
}

#[test]
fn descriptors_expose_schema_and_source() {
    let class = ComponentClass::builder("with-schema", ComponentCategory::Misc)
        .config::<WithSchema>()
        .unit_factory(|ctx: &ComponentBuildCtx<'_>| -> OmniResult<Box<dyn Unit>> {
            Ok(Box::new(Dummy { id: ctx.id.clone() }))
        })
        .build()
        .expect("schema class");
    let mut catalog = ComponentCatalog::new();
    catalog.insert(class).expect("insert");
    let descriptors = catalog.descriptors();
    assert_eq!(descriptors.len(), 1);
    assert_eq!(descriptors[0].kind, "with-schema");
    assert_eq!(descriptors[0].source, ComponentSource::Builtin);
    assert_eq!(descriptors[0].caps, 0);
    let schema = descriptors[0].schema.as_ref().expect("schema");
    assert!(schema["properties"]["count"].is_object());
    assert!(catalog.schema("with-schema").is_some());
}

#[test]
fn malformed_schema_is_rejected() {
    let error = match ComponentClass::builder("bad-schema", ComponentCategory::Misc)
        .schema("{not json")
        .unit_factory(|ctx: &ComponentBuildCtx<'_>| -> OmniResult<Box<dyn Unit>> {
            Ok(Box::new(Dummy { id: ctx.id.clone() }))
        })
        .build()
    {
        Ok(_) => panic!("bad schema accepted"),
        Err(error) => error,
    };
    assert!(matches!(error, ComponentError::InvalidClass { .. }));
}
