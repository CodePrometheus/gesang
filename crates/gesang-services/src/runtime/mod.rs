//! Official default [`gesang_core::InstanceProvider`] drivers for local and Kubernetes runtimes.

mod kubernetes;
mod local;

pub use kubernetes::{KubernetesRuntimeClass, KubernetesRuntimeConfig, KubernetesRuntimeProvider};
pub use local::{
    ContainerCliExecutor, LocalExecutor, LocalExecutorKind, LocalInstanceSpec, LocalInstanceState,
    LocalRuntimeConfig, LocalRuntimeProvider,
};
