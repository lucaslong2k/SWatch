use std::future::Future;
use std::sync::Arc;

use tokio::sync::Semaphore;

use crate::config::hardware_profile::HardwareProfile;
use crate::utils::api_response::AppError;

/// Adaptive `WorkerPool` capping heavy concurrent background tasks (`max(1, num_cpus / 2)`).
pub struct TaskManager {
    semaphore: Arc<Semaphore>,
    capacity: usize,
}

impl TaskManager {
    pub fn new(hardware: &HardwareProfile) -> Self {
        let capacity = hardware.worker_concurrency_cap.max(1);
        Self {
            semaphore: Arc::new(Semaphore::new(capacity)),
            capacity,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub async fn run_limited<T, F>(&self, work: F) -> Result<T, AppError>
    where
        F: Future<Output = Result<T, AppError>>,
    {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| AppError::Internal("WorkerPool đã đóng".into()))?;
        work.await
    }

    pub fn spawn_limited<F>(&self, work: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let sem = self.semaphore.clone();
        tokio::spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return;
            };
            work.await;
        });
    }
}
