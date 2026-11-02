use bot::commands::Command;
use config::Config;
use db::Db;
use log;
use pretty_env_logger;
use std::sync::Arc;
use teloxide::{
    prelude::*,
    types::{BotCommandScope, Recipient},
    utils::command::BotCommands,
};
use tokio;
mod bot;
mod callback;
mod config;
mod db;
mod digest;
mod invite;
mod models;
mod notify;
mod releases;
mod reminders;
mod schedule;
mod service;
mod text;
mod web;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();

    pretty_env_logger::init();
    log::info!("Starting bot...");

    let config = Arc::new(Config::from_env()?);
    let db = Db::connect(&config.database_url).await?;
    let bot = Bot::from_env();

    // Меню команд не критично для работы, поэтому ошибку только логируем.
    // Например, "chat not found", если репетитор ещё не писал боту.
    if let Err(err) = set_command_menus(&bot, &config).await {
        log::warn!("Не удалось обновить меню команд: {err}");
    }

    tokio::spawn(reminders::run(bot.clone(), config.clone(), db.clone()));
    tokio::spawn(digest::run(bot.clone(), config.clone(), db.clone()));
    tokio::spawn(releases::announce(bot.clone(), config.clone(), db.clone()));
    if config.webapp_url.is_some() {
        tokio::spawn(web::serve(web::AppState {
            config: config.clone(),
            db: db.clone(),
            bot: bot.clone(),
        }));
    } else {
        log::info!("WEBAPP_URL не задан, веб-приложение выключено");
    }

    Dispatcher::builder(bot, bot::schema())
        .dependencies(dptree::deps![config, db])
        .enable_ctrlc_handler()
        .build()
        .dispatch()
        .await;

    Ok(())
}

/// Всем показываем только общие команды, репетитору в личном чате — все.
async fn set_command_menus(bot: &Bot, config: &Config) -> ResponseResult<()> {
    bot.set_my_commands(Command::public_commands()).await?;
    bot.set_my_commands(Command::bot_commands())
        .scope(BotCommandScope::Chat {
            chat_id: Recipient::Id(ChatId(config.id)),
        })
        .await?;
    Ok(())
}
