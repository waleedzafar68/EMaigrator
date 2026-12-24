//! What a fake server can be told to do in place of its real answer.

#[derive(Clone, Debug)]
pub enum Fault {
    Status(u16),
    StatusWithRetryAfter(u16, String),
    DropConnection,
    /// The change happens, the answer is lost.
    ApplyThenDrop,
    /// The change happens, the answer is this status with this `Retry-After`.
    ApplyThenStatus(u16, String),
    Delay(std::time::Duration),
}
