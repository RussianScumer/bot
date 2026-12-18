use bot::commands::Command;
use bot::context::AppContext;
use config::{Config, Configs};
use db::Db;
use log;
use pretty_env_logger;
use std::sync::Arc;
use teloxide::{
    prelude::*,
    types::{BotCommandScope, MenuButton, Recipient, WebAppInfo},
    utils::command::BotCommands,
};
use tokio;
mod bot;
mod callback;
mod config;
mod consumption;
mod db;
mod digest;
mod homework_reminders;
mod invite;
mod jobs;
mod login_throttle;
mod models;
mod notify;
mod payment_reminders;
mod push;
mod registration;
mod releases;
mod reminders;
mod rich;
mod schedule;
mod service;
mod storage;
mod text;
mod web;
mod web_account;
mod web_login;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();

    pretty_env_logger::init();
    log::info!("Starting bot...");

    let config = Arc::new(Config::from_env()?);
    // Один флаг на процесс: мастер в боте и Mini App читают одно значение.
    // По умолчанию закрыт; открывает только явный PUBLIC_REGISTRATION.
    let registration_open = config::public_registration()?;
    let db = Db::connect(&config.database_url).await?;
    // Все прежние строки и первый кабинет: до настроек, jobs, веба и диспетчера.
    db.bootstrap_owner(config.id).await?;
    // Настройки расписания живут в базе: env — только seed первого старта.
    let seed = config.behavior();
    let stored = db.scoped(config.id).ensure_app_settings(&seed.to_row()).await?;
    config.set_behavior(crate::config::BehaviorSettings::from_row(stored)?);
    // Один кэш настроек на процесс: меню ниже, AppContext и слайсы 4–5.
    // Fallback — снимок env до `set_behavior`: настройки прежнего кабинета не
    // должны становиться умолчанием для кабинета без строки настроек.
    let configs = Arc::new(Configs::with_fallback(config.clone(), seed));
    let ctx = AppContext::new(config.clone(), configs.clone(), db.clone())
        .with_registration(registration_open);
    // Push не критичен для работы: любая ошибка только логируется, бот продолжает без него.
    push::init(config.fcm_service_account.as_deref(), db.clone());
    // Свой адрес Bot API (TELOXIDE_API_URL): локальная разработка без Telegram
    // (webapp/scripts/dev-bot-api.mjs) или свой сервер Bot API.
    let bot = match std::env::var("TELOXIDE_API_URL") {
        Ok(url) => Bot::from_env().set_api_url(
            url.parse()
                .map_err(|_| anyhow::anyhow!("TELOXIDE_API_URL должен быть адресом вида http://127.0.0.1:8081"))?,
        ),
        Err(_) => Bot::from_env(),
    };

    // Меню команд не критичны для работы, поэтому ошибку только логируем.
    // Например, "chat not found", если репетитор ещё не писал боту.
    match db.active_tutors().await {
        Ok(tutors) => {
            for tutor in tutors {
                let menu_config = match configs.get(&db.scoped(tutor)).await {
                    Ok(menu_config) => menu_config,
                    Err(err) => {
                        log::warn!("Не удалось прочитать настройки кабинета {tutor}: {err:#}");
                        continue;
                    }
                };
                if set_command_menus(&bot, &menu_config).await.is_err() {
                    log::warn!(
                        "Не удалось обновить меню команд кабинета {tutor}: ошибка Telegram"
                    );
                }
            }
        }
        Err(err) => log::warn!("Не удалось получить список кабинетов: {err:#}"),
    }

    tokio::spawn(reminders::run(bot.clone(), configs.clone(), db.clone()));
    tokio::spawn(payment_reminders::run(bot.clone(), configs.clone(), db.clone()));
    tokio::spawn(consumption::run(bot.clone(), configs.clone(), db.clone()));
    tokio::spawn(homework_reminders::run(bot.clone(), configs.clone(), db.clone()));
    tokio::spawn(digest::run(bot.clone(), configs.clone(), db.clone()));
    tokio::spawn(releases::announce(bot.clone(), configs.clone(), db.clone()));
    if config.webapp_url.is_some() {
        tokio::spawn(web::serve(web::AppState {
            config: config.clone(),
            configs: configs.clone(),
            db: db.clone(),
            bot: bot.clone(),
            registration_open,
        }));
    } else {
        log::info!("WEBAPP_URL не задан, веб-приложение выключено");
    }

    Dispatcher::builder(bot, bot::schema())
        .dependencies(dptree::deps![ctx])
        .enable_ctrlc_handler()
        .build()
        .dispatch()
        .await;

    Ok(())
}

/// Всем показываем только общие команды, репетитору в личном чате — все и кнопка веб-приложения.
async fn set_command_menus(bot: &Bot, config: &Config) -> ResponseResult<()> {
    bot.set_my_commands(Command::public_commands()).await?;
    bot.set_my_commands(Command::bot_commands())
        .scope(BotCommandScope::Chat {
            chat_id: Recipient::Id(ChatId(config.id)),
        })
        .await?;
    // Кнопка меню в чате репетитора открывает веб-приложение; без WEBAPP_URL — обычное меню.
    let menu_button = match &config.webapp_url {
        Some(url) => MenuButton::WebApp {
            text: "Приложение".to_string(),
            web_app: WebAppInfo { url: url.clone() },
        },
        None => MenuButton::Default,
    };
    bot.set_chat_menu_button()
        .chat_id(ChatId(config.id))
        .menu_button(menu_button)
        .await?;
    Ok(())
}
