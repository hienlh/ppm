//! What a finished run tells the notification dispatcher (`notifyRunFinished`: a `schedule` event with
//! the schedule's name, status, output or error, cost and ids). The dispatcher belongs to the
//! Notifications work and is joined to this at integration; until then every finished run says so on
//! stderr, so a gate cannot pass with this undone unnoticed.
pub fn run_finished(name: &str, id: i64, status: &str, _output: &str, _error: Option<&str>, _cost: Option<f64>) {
    eprintln!("Schedule {id} ({name}) {status}: notification NOT delivered, the dispatcher is not integrated yet");
}
