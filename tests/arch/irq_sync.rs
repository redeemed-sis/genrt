//! Architecture tests inject IRQs explicitly. Kernel tests use real guards.
pub struct IrqSpinLock<T>(std::sync::Mutex<T>);
impl<T> IrqSpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0.lock().unwrap()
    }
    pub fn try_lock(&self) -> Option<std::sync::MutexGuard<'_, T>> {
        self.0.try_lock().ok()
    }
}
