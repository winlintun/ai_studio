//! Reversible Plugin Kernel (`Fiber`, `ServiceRegistry`, `EventBus`, `ToolRegistry`).
//!
//! Conceptually inspired by Cordis / DeepSeek Harness (reversible registrations,
//! capability seams, scoped plugin fibers) — written from scratch in pure Rust.

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use serde_json::Value;

use crate::provider::ToolSpec;

type EventHandler = Arc<dyn Fn(&Value) + Send + Sync>;

/// Publish-subscribe event bus with reversible listener IDs and bounded history.
#[derive(Default)]
pub struct EventBus {
    next_id: AtomicU64,
    listeners: RwLock<HashMap<String, Vec<(u64, EventHandler)>>>,
    recent: RwLock<VecDeque<String>>,
}

impl EventBus {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Subscribe to `event_name`; returns a unique listener ID for removal.
    pub fn subscribe<F>(&self, event_name: impl Into<String>, handler: F) -> u64
    where
        F: Fn(&Value) + Send + Sync + 'static,
    {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let name = event_name.into();
        if let Ok(mut map) = self.listeners.write() {
            map.entry(name).or_default().push((id, Arc::new(handler)));
        }
        id
    }

    /// Remove a previously registered listener by `(event_name, id)`.
    pub fn unsubscribe(&self, event_name: &str, id: u64) {
        if let Ok(mut map) = self.listeners.write() {
            if let Some(list) = map.get_mut(event_name) {
                list.retain(|(existing, _)| *existing != id);
            }
        }
    }

    /// Emit `event_name` with `payload` to all active subscribers.
    pub fn emit(&self, event_name: &str, payload: Value) {
        if let Ok(mut rec) = self.recent.write() {
            if rec.len() >= 32 {
                rec.pop_front();
            }
            rec.push_back(event_name.to_string());
        }
        let snapshot: Vec<EventHandler> = self
            .listeners
            .read()
            .ok()
            .and_then(|map| map.get(event_name).cloned())
            .unwrap_or_default()
            .into_iter()
            .map(|(_, h)| h)
            .collect();
        for handler in snapshot {
            handler(&payload);
        }
    }

    /// Recent emitted event names (newest last, capped to 32).
    pub fn recent_events(&self) -> Vec<String> {
        self.recent
            .read()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }
}

/// Typed service registry (`capability-seams` service container).
#[derive(Default)]
pub struct ServiceRegistry {
    services: RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
}

impl ServiceRegistry {
    pub fn register<T: Send + Sync + 'static>(&self, svc: T) -> TypeId {
        let tid = TypeId::of::<T>();
        if let Ok(mut map) = self.services.write() {
            map.insert(tid, Arc::new(svc));
        }
        tid
    }

    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        let tid = TypeId::of::<T>();
        let raw = self.services.read().ok()?.get(&tid)?.clone();
        raw.downcast::<T>().ok()
    }

    pub fn unregister_by_id(&self, tid: TypeId) {
        if let Ok(mut map) = self.services.write() {
            map.remove(&tid);
        }
    }
}

/// Dynamic tool catalog (`tool-catalog`).
#[derive(Default)]
pub struct ToolRegistry {
    tools: RwLock<BTreeMap<String, ToolSpec>>,
}

impl ToolRegistry {
    pub fn register(&self, spec: ToolSpec) -> String {
        let name = spec.name.clone();
        if let Ok(mut map) = self.tools.write() {
            map.insert(name.clone(), spec);
        }
        name
    }

    pub fn unregister(&self, name: &str) {
        if let Ok(mut map) = self.tools.write() {
            map.remove(name);
        }
    }

    pub fn list(&self) -> Vec<ToolSpec> {
        self.tools
            .read()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }
}

/// Read-only runtime snapshot for GUI Monitor / diagnostics.
#[derive(Debug, Clone, Default)]
pub struct HarnessSnapshot {
    pub active_fibers: Vec<String>,
    pub registered_tools: Vec<String>,
    pub recent_events: Vec<String>,
}

struct KernelInner {
    events: Arc<EventBus>,
    services: ServiceRegistry,
    tools: ToolRegistry,
    fibers: RwLock<Vec<String>>,
}

/// Top-level Harness Kernel coordinating fibers, services, tools, and events.
#[derive(Clone)]
pub struct HarnessKernel {
    inner: Arc<KernelInner>,
}

impl Default for HarnessKernel {
    fn default() -> Self {
        Self::new()
    }
}

impl HarnessKernel {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(KernelInner {
                events: EventBus::new(),
                services: ServiceRegistry::default(),
                tools: ToolRegistry::default(),
                fibers: RwLock::new(Vec::new()),
            }),
        }
    }

    /// Mount a named plugin fiber. All registrations made through the returned
    /// [`Fiber`] are automatically reversed on [`Fiber::dispose`] or drop.
    pub fn mount_fiber(&self, name: impl Into<String>) -> Fiber {
        let name = name.into();
        if let Ok(mut list) = self.inner.fibers.write() {
            list.push(name.clone());
        }
        Fiber {
            name,
            kernel: self.clone(),
            service_ids: Vec::new(),
            event_subs: Vec::new(),
            tool_names: Vec::new(),
            disposed: false,
        }
    }

    pub fn events(&self) -> Arc<EventBus> {
        self.inner.events.clone()
    }

    pub fn emit(&self, event_name: &str, payload: Value) {
        self.inner.events.emit(event_name, payload);
    }

    pub fn get_service<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.inner.services.get::<T>()
    }

    pub fn list_tools(&self) -> Vec<ToolSpec> {
        self.inner.tools.list()
    }

    pub fn snapshot(&self) -> HarnessSnapshot {
        let active_fibers = self
            .inner
            .fibers
            .read()
            .map(|f| f.clone())
            .unwrap_or_default();
        let registered_tools = self
            .inner
            .tools
            .list()
            .into_iter()
            .map(|t| t.name)
            .collect();
        let recent_events = self.inner.events.recent_events();
        HarnessSnapshot {
            active_fibers,
            registered_tools,
            recent_events,
        }
    }
}

/// Scoped plugin fiber with automatic reversible cleanup (Cordis pattern).
pub struct Fiber {
    name: String,
    kernel: HarnessKernel,
    service_ids: Vec<TypeId>,
    event_subs: Vec<(String, u64)>,
    tool_names: Vec<String>,
    disposed: bool,
}

impl Fiber {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Register a service owned by this fiber; removed automatically on dispose.
    pub fn register_service<T: Send + Sync + 'static>(&mut self, svc: T) {
        let tid = self.kernel.inner.services.register(svc);
        self.service_ids.push(tid);
    }

    /// Subscribe to an event; unsubscribed automatically on dispose.
    pub fn on_event<F>(&mut self, event_name: impl Into<String>, handler: F)
    where
        F: Fn(&Value) + Send + Sync + 'static,
    {
        let ev = event_name.into();
        let id = self.kernel.inner.events.subscribe(ev.clone(), handler);
        self.event_subs.push((ev, id));
    }

    /// Register a tool in the catalog; unregistered automatically on dispose.
    pub fn register_tool(&mut self, spec: ToolSpec) {
        let name = self.kernel.inner.tools.register(spec);
        self.tool_names.push(name);
    }

    /// Reverse every registration made by this fiber.
    pub fn dispose(&mut self) {
        if self.disposed {
            return;
        }
        self.disposed = true;
        for tid in self.service_ids.drain(..) {
            self.kernel.inner.services.unregister_by_id(tid);
        }
        for (ev, id) in self.event_subs.drain(..) {
            self.kernel.inner.events.unsubscribe(&ev, id);
        }
        for tool in self.tool_names.drain(..) {
            self.kernel.inner.tools.unregister(&tool);
        }
        if let Ok(mut list) = self.kernel.inner.fibers.write() {
            if let Some(pos) = list.iter().position(|n| n == &self.name) {
                list.remove(pos);
            }
        }
    }
}

impl Drop for Fiber {
    fn drop(&mut self) {
        self.dispose();
    }
}
