//! A layer over stock Seaography that closes the write-path gaps agents
//! fall into: hook composition that silently drops the save hook,
//! all-or-nothing mutation bundles, hook-free update/delete, unscoped
//! creates, row-less post-save events, and row hooks that cannot inspect a
//! complete mutation write set. Each gap becomes one call here.
//!
//! - [`Serializer`] is the DRF-shaped object bound per mutation view and
//!   model. It owns per-row `validate()`, persistence owners
//!   `create()`/`update()` wrapping a callable default, list-level
//!   `validate_list()` over the complete write set, and post-commit
//!   `on_commit()`. It is the only public way to declare data rules; the
//!   old declaration sites (`ComposedHooks`, `ComposedWriteSetHooks`,
//!   `WriteSetHook`) are internal machinery the serializer compiles down to.
//!   Callers attach a fresh [`SignalBuffer`] per request for `on_commit()`
//!   delivery.
//! - [`register_action`] publishes a custom command mutation whose
//!   orchestration is one application-authored [`Action`] — Seaolim's view,
//!   in DRF's sense. The action receives an [`ActionContext`]
//!   (`get_object`, `get_serializer`, `get_serializer_for`) and never a
//!   database handle; each [`BoundSerializer::save`] is one independently
//!   committed stage running the entity's full serializer lifecycle, and
//!   [`CurrentAction`] carries the action's name to guards and slots.
//! - [`register_generated_mutations`] publishes a chosen subset of the
//!   generated mutation bundle.
//! - [`register_hooked_create_one`], [`register_hooked_update`], and
//!   [`register_hooked_delete`] are SDL-identical replacements that drive
//!   each write through the serializer bound for that view and model, run
//!   `before_active_model_save` per row, and enforce `entity_filter` on
//!   create.
//! - [`register_restricted_model_mutation`] and
//!   [`register_restricted_model_set_mutation`] keep an existing flattened
//!   field while handing its resolver, transaction, serializer slots, and
//!   persistence to the library — one row and a complete row set
//!   respectively.
//!
//! The README explains each trap with before/after code. The tests double
//! as usage examples. `docs/seaography-drf-parity.md` records what stock
//! Seaography did at the pinned version; ADR 0001 records why this is a
//! library and not a fork.

pub mod action;
pub mod action_context;
pub mod arguments;
mod composed_hooks;
pub mod generated_mutations;
mod hooked_create_batch_mutation;
pub mod hooked_create_one_mutation;
pub mod hooked_delete_mutation;
pub mod hooked_update_mutation;
pub mod mutation_error;
pub mod restricted_model_mutation;
pub mod restricted_model_set_mutation;
pub mod serializer;
mod signals;
mod write_set_hooks;

pub use action::{register_action, Action, ActionField, CurrentAction};
pub use action_context::{ActionContext, BoundSerializer};
pub use arguments::{id_argument, string_argument};
pub use generated_mutations::{register_generated_mutations, GeneratedMutations};
pub use hooked_create_one_mutation::register_hooked_create_one;
pub use hooked_delete_mutation::register_hooked_delete;
pub use hooked_update_mutation::register_hooked_update;
pub use mutation_error::{error_keys, mutation_error, ErrorExtension};
pub use restricted_model_mutation::{
    register_restricted_model_mutation, ModelWrite, PreparedModelWrite, RestrictedModelMutation,
    RestrictedMutationField, WritePermit,
};
pub use restricted_model_set_mutation::{
    register_restricted_model_set_mutation, ModelSetWrite, PreparedModelSet,
    RestrictedModelSetMutation,
};
pub use serializer::{DefaultCreate, DefaultUpdate, Serializer, ViewSerializers, WriteSetEntry};
pub use signals::SignalBuffer;
