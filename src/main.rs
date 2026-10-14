use log;
use pretty_env_logger;
use teloxide::prelude::*;
use tokio;

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();

    pretty_env_logger::init();
    log::info!("Starting bot...");

    let bot = Bot::from_env();

    teloxide::repl(bot, |bot: Bot, msg: Message| async move {
        if let Some(text) = msg.text() {
            bot.send_message(msg.chat.id, text).await?;
            if let Some(user) = &msg.from {
                log::info!("{}", user.username.as_deref().unwrap_or("no username"));
            }
        }
        Ok(())
    })
    .await;
}
