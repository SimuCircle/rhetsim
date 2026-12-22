//! Built-in component catalog and self-registration.

use crate::behavior::AttachRole;
use crate::class::{
    ComponentCategory, ComponentClass, ComponentError, ComponentFactory, ModelDesc,
};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

/// Shared mutable catalog handle used by runtime session registries.
///
/// Session load/unload commands update this handle while the realizer,
/// hotplug factories and slot containers read from the same catalog.
pub type SharedCatalog = Arc<RwLock<ComponentCatalog>>;

/// Wrap a catalog in a runtime shared handle.
pub fn shared_catalog(catalog: ComponentCatalog) -> SharedCatalog {
    Arc::new(RwLock::new(catalog))
}

/// A function that constructs one component class.
pub type ClassFactory = fn() -> Result<ComponentClass, ComponentError>;

/// Distributed slice populated by `register_component!`.
#[linkme::distributed_slice]
pub static COMPONENT_CLASSES: [ClassFactory] = [..];

/// One model contribution from an independent model crate.
pub struct ModelProvider {
    /// Canonical component kind this model plugs into.
    pub kind: &'static str,
    /// Model descriptors paired with their factories.
    pub entries: Vec<(ModelDesc, ComponentFactory)>,
}

/// A function that constructs one model provider registration.
pub type ModelProviderFactory = fn() -> Result<ModelProvider, ComponentError>;

/// Distributed slice populated by `register_model_provider!`.
#[linkme::distributed_slice]
pub static MODEL_PROVIDERS: [ModelProviderFactory] = [..];

/// Immutable catalog of component classes, keyed by canonical kind.
#[derive(Default, Clone)]
pub struct ComponentCatalog {
    classes: BTreeMap<String, Arc<ComponentClass>>,
}

impl ComponentCatalog {
    /// Create an empty catalog.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build the catalog from all linked component and model-provider
    /// registrations.
    pub fn builtin() -> Result<Self, ComponentError> {
        let mut classes: BTreeMap<String, ComponentClass> = BTreeMap::new();
        for factory in COMPONENT_CLASSES.iter() {
            let class = factory()?;
            if classes.contains_key(&class.kind) {
                return Err(ComponentError::DuplicateKind(class.kind));
            }
            classes.insert(class.kind.clone(), class);
        }
        for factory in MODEL_PROVIDERS.iter() {
            let provider = factory()?;
            let class =
                classes
                    .get_mut(provider.kind)
                    .ok_or_else(|| ComponentError::InvalidClass {
                        kind: provider.kind.to_string(),
                        message: "model provider references an unknown component kind".to_string(),
                    })?;
            for (model, model_factory) in provider.entries {
                class
                    .add_model_provider(model, model_factory)
                    .map_err(|error| match error {
                        ComponentError::InvalidClass { message, .. } => {
                            ComponentError::InvalidClass {
                                kind: provider.kind.to_string(),
                                message,
                            }
                        }
                        other => other,
                    })?;
            }
        }
        let mut catalog = Self::new();
        for (_, class) in classes {
            // Model providers may have added fidelities/models after the
            // class was built; re-run the A1 evidence gate on the merged
            // class so no shell enters the catalog.
            crate::conformance::check_models(&class).map_err(|message| {
                ComponentError::InvalidClass {
                    kind: class.kind.clone(),
                    message,
                }
            })?;
            catalog.insert(class)?;
        }
        Ok(catalog)
    }

    /// Insert a class; duplicate kinds are hard errors.
    pub fn insert(&mut self, class: ComponentClass) -> Result<(), ComponentError> {
        if self.classes.contains_key(&class.kind) {
            return Err(ComponentError::DuplicateKind(class.kind));
        }
        self.classes.insert(class.kind.clone(), Arc::new(class));
        Ok(())
    }

    /// Look up a class by canonical kind.
    pub fn get(&self, kind: &str) -> Option<&Arc<ComponentClass>> {
        self.classes.get(kind)
    }

    /// Remove a class by canonical kind, returning it when present.
    pub fn remove(&mut self, kind: &str) -> Option<Arc<ComponentClass>> {
        self.classes.remove(kind)
    }

    /// Sorted list of known kinds.
    pub fn known_kinds(&self) -> Vec<&str> {
        self.classes.keys().map(String::as_str).collect()
    }

    /// Plain-data descriptors for every class, sorted by kind.
    pub fn descriptors(&self) -> Vec<crate::class::ComponentDescriptor> {
        self.classes
            .values()
            .map(|class| class.descriptor())
            .collect()
    }

    /// Configuration schema for one kind, when the class provides one.
    pub fn schema(&self, kind: &str) -> Option<&serde_json::Value> {
        self.get(kind).and_then(|class| class.schema_json.as_ref())
    }

    /// Classes in one category, sorted by kind.
    pub fn by_category(&self, category: ComponentCategory) -> Vec<&Arc<ComponentClass>> {
        self.classes
            .values()
            .filter(|class| class.category == category)
            .collect()
    }

    /// First class declaring the given generic attachment role.
    pub fn find_by_attach(&self, role: AttachRole) -> Option<&Arc<ComponentClass>> {
        self.classes
            .values()
            .find(|class| class.behavior.attach == Some(role))
    }

    /// Number of registered classes.
    pub fn len(&self) -> usize {
        self.classes.len()
    }

    /// Whether the catalog is empty.
    pub fn is_empty(&self) -> bool {
        self.classes.is_empty()
    }
}
