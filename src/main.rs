use bot::commands::Command;
use log;
use pretty_env_logger;
use teloxide::{prelude::*, utils::command::BotCommands};
use tokio;
mod bot;
mod callback;
mod config;
mod db;
mod models;
mod notify;
mod reminders;
mod schedule;
mod text;

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();

    pretty_env_logger::init();
    log::info!("Starting bot...");

    let bot = Bot::from_env();

    Command::repl(bot.clone(), answer).await;
}

async fn answer(bot: Bot, msg: Message, cmd: Command) -> ResponseResult<()> {
    match cmd {
        Command::Start => {
            if let Some(user) = &msg.from {
                let mut result = String::new();
                result.push_str("Help to see commands");
                result.push_str(" ");
                result.push_str(user.username.as_deref().unwrap_or("no username"));
                bot.send_message(msg.chat.id, "Help to see commands")
                    .await?;
            }
        }
        Command::Help => {
            bot.send_message(msg.chat.id, Command::descriptions().to_string())
                .await?;
        }
        Command::My => {
            bot.send_message(msg.chat.id, "WIP").await?;
        }
        Command::Week => {
            bot.send_message(msg.chat.id, "WIP").await?;
        }
        Command::Add => {
            bot.send_message(msg.chat.id, "WIP").await?;
        }
        Command::Echo(text) => {
            if let Some(user) = &msg.from {
                let mut result = String::new();
                result.push_str(&text);
                result.push_str(" ");
                result.push_str(user.username.as_deref().unwrap_or("no username"));
                bot.send_message(msg.chat.id, result).await?;
            }
        }
        Command::AddStudent(text) => {
            bot.send_message(msg.chat.id, text).await?;
        }
    }
    Ok(())
}
