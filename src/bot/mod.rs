pub mod context;
pub mod commands;
pub mod duration;
pub mod flow;
pub mod groups;
pub mod homework;
pub mod keyboards;
pub mod lessons;
pub mod materials;
pub mod registration;
pub mod reschedule;
pub mod role;
pub mod stream;

use teloxide::{RequestError, dispatching::UpdateHandler, prelude::*};

/// Схема диспетчера: команды идут в `commands`, остальные сообщения — в `materials`,
/// нажатия кнопок — в `flow`.
pub fn schema() -> UpdateHandler<RequestError> {
    dptree::entry()
        .branch(
            Update::filter_message()
                .filter_command::<commands::Command>()
                .endpoint(commands::answer),
        )
        .branch(Update::filter_message().endpoint(materials::on_message))
        .branch(Update::filter_callback_query().endpoint(flow::on_callback))
}
