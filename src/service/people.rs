//! Ученики, приглашения, состав групп и ссылка на трансляцию: проверки, запись в базу
//! и сообщения. Экранов здесь нет.

use super::{BAD_MINUTES, Refusal, now_utc};
use crate::config::Config;
use crate::db::{Db, PasswordResetError, WebParent, WebStudent};
use crate::models::{Group, InviteKind, Parent, Student, StudentComment, User, Who};
use crate::{invite, notify, text, web_account::WebAccountError};
use anyhow::{Context, Result};
use chrono::NaiveDateTime;
use std::fmt;
use teloxide::prelude::*;
use url::Url;

/// Группы нет: бот показывает экран «Группы нет в списке». HTTP 404.
pub const GROUP_GONE: &str = "Группы нет в списке";
/// Ученика нет или он не активен. HTTP 404.
pub const STUDENT_GONE: &str = "Ученика нет в списке";
/// Сообщение репетитора не разобралось как ссылка. HTTP 422.
pub const NOT_A_LINK: &str = "Это не ссылка. Пришлите ссылку, которая начинается с https://";
const BAD_USER: &str = "Укажите @username или числовой id";
const NO_NAME: &str = "Укажите имя ученика";
/// Телефон не нормализуется в логин. HTTP 422.
pub const BAD_PHONE: &str = "Укажите телефон: от 10 до 15 цифр";
/// Логин уже занят другим входом, в том числе удалённым. HTTP 422.
pub const PHONE_TAKEN: &str = "Этот номер уже используется для входа";
/// У ученика нет входа по паролю. HTTP 404.
pub const NO_WEB_ACCOUNT: &str = "У ученика нет входа по паролю";
/// Родителя нет или он не активен. HTTP 404.
pub const PARENT_GONE: &str = "Родителя нет в списке";
/// У родителя нет входа по паролю. HTTP 404.
pub const NO_PARENT_WEB_ACCOUNT: &str = "У родителя нет входа по паролю";
/// Вход общий с другим кабинетом: пароль меняет только сам пользователь. HTTP 409.
pub const SHARED_PASSWORD: &str = "Пароль меняет только сам пользователь";
const NO_PARENT_NAME: &str = "Укажите имя родителя";
/// Текст заметки пуст после обрезки. HTTP 422.
const NO_COMMENT_TEXT: &str = "Укажите текст комментария";

/// Кто ученик: по @username или по числовому Telegram id.
#[derive(Debug, PartialEq)]
pub enum StudentRef<'a> {
    Username(&'a str),
    Id(i64),
}

impl fmt::Display for StudentRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StudentRef::Username(username) => write!(f, "@{username}"),
            StudentRef::Id(id) => write!(f, "{id}"),
        }
    }
}

/// Разбирает «@username» или числовой id.
pub fn parse_student_ref(who: &str) -> Option<StudentRef<'_>> {
    match who.strip_prefix('@') {
        // В username Telegram бывают только латиница, цифры и «_».
        Some(username)
            if !username.is_empty()
                && username
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_') =>
        {
            Some(StudentRef::Username(username))
        }
        Some(_) => None,
        None => who.parse().ok().map(StudentRef::Id),
    }
}

/// Добавленный ученик и дошло ли ему сообщение.
#[derive(Debug, Clone)]
pub struct Added {
    pub student: Student,
    pub delivered: bool,
}

impl Added {
    pub fn done_text(&self) -> String {
        if self.delivered {
            format!("Ученик добавлен: {}", self.student.name)
        } else {
            format!(
                "Ученик добавлен: {}, но сообщение ему не доставлено",
                self.student.name
            )
        }
    }
}

/// Новое приглашение.
#[derive(Debug, Clone)]
pub struct NewInvite {
    pub name: String,
    pub link: String,
    /// Местное время.
    pub expires: NaiveDateTime,
    /// Кем делает принявшего: учеником или родителем.
    pub kind: InviteKind,
}

impl NewInvite {
    pub fn done_text(&self) -> String {
        let who = match self.kind {
            InviteKind::Student => "ученика",
            InviteKind::Parent => "родителя",
        };
        format!(
            "Приглашение для {who} «{}» действует до {}. Перешлите ему ссылку:\n{}",
            self.name,
            text::moment(self.expires),
            self.link
        )
    }
}

/// Состав группы после действия.
#[derive(Debug, Clone)]
pub struct Membership {
    pub student: Student,
    pub member: bool,
    pub delivered: bool,
}

impl Membership {
    pub fn note(&self) -> String {
        let mut note = match self.member {
            true => format!("Добавлен: {}", self.student.name),
            false => format!("Убран: {}", self.student.name),
        };
        if !self.delivered {
            note.push_str("\nУченику сообщение не доставлено");
        }
        note
    }
}

/// Ссылка из текста сообщения: http или https, без пробелов, с доменом вида `a.b`.
/// Telegram не принимает в кнопке `localhost`, IP-адреса и хосты без точки.
pub fn parse_link(text: &str) -> Option<Url> {
    let text = text.trim();
    if text.chars().any(char::is_whitespace) {
        return None;
    }
    let url = Url::parse(text).ok()?;
    let web = matches!(url.scheme(), "http" | "https");
    (web && url.domain().is_some_and(|d| d.contains('.'))).then_some(url)
}

/// Ищет пользователя среди тех, кто писал боту.
pub async fn find_user(db: &Db, who: &StudentRef<'_>) -> Result<Result<User, Refusal>> {
    let user = match who {
        StudentRef::Username(username) => db.user_by_username(username).await?,
        // Отрицательные id — синтетические web-аккаунты: в Telegram их нет.
        // Такой id не должен находиться поиском «кто писал боту».
        StudentRef::Id(id) if *id <= 0 => {
            return Ok(Err(Refusal::Invalid(BAD_USER.to_string())));
        }
        StudentRef::Id(id) => db.user_by_id(*id).await?,
    };
    match user {
        Some(user) => Ok(Ok(user)),
        // Боту нельзя написать первым: Telegram пускает только тех, кто сам открыл чат.
        None => Ok(Err(Refusal::Invalid(format!(
            "{who} ещё не писал боту. Попросите ученика открыть бота и нажать /start, \
             потом повторите команду"
        )))),
    }
}

/// Ученик кабинета для `/delstudent` по `@username` или id. Синтетический
/// web-id ищется только среди записей кабинета, поэтому удаление не требует
/// глобальной таблицы `users`. `@username` сначала разрешается в id (identity),
/// но запись обязана принадлежать кабинету; чужой и несуществующий аккаунт
/// дают одинаковый `None` и не подтверждают своё существование.
pub async fn student_for_removal(db: &Db, who: &StudentRef<'_>) -> Result<Option<Student>> {
    let Some(user_id) = user_id_for_removal(db, who).await? else {
        return Ok(None);
    };
    db.student_by_user_id(user_id).await
}

/// Родитель кабинета для `/delparent` по тем же правилам, что и ученик.
pub async fn parent_for_removal(db: &Db, who: &StudentRef<'_>) -> Result<Option<Parent>> {
    let Some(user_id) = user_id_for_removal(db, who).await? else {
        return Ok(None);
    };
    db.parent_by_user_id(user_id).await
}

/// Id для удаления: число берётся как есть (включая синтетические web-id),
/// username — из глобальной identity, без чтения имени и роли.
async fn user_id_for_removal(db: &Db, who: &StudentRef<'_>) -> Result<Option<i64>> {
    match who {
        StudentRef::Id(id) => Ok(Some(*id)),
        StudentRef::Username(username) => Ok(db.user_by_username(username).await?.map(|u| u.id)),
    }
}

/// Делает пользователя учеником и сообщает ему. Имя не указали: берём из Telegram.
pub async fn add_user(
    bot: &Bot,
    db: &Db,
    user: &User,
    name: Option<&str>,
    tutor: &str,
) -> Result<Added> {
    let name = name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| user.name.clone());
    let student = db.add_student(user.id, &name, None).await?;

    // Ученик уже есть в users, значит писал боту, но мог его заблокировать:
    // ученик при этом всё равно добавлен, просто сообщаем репетитору.
    let notice = format!("Вас добавили к репетитору {tutor}");
    let delivered = notify::send(bot, student.user_id, notice).await;
    Ok(Added { student, delivered })
}

/// Добавляет ученика по «@username» или числовому id.
pub async fn add_student(
    bot: &Bot,
    db: &Db,
    user: &str,
    name: Option<&str>,
    tutor: &str,
) -> Result<Result<Added, Refusal>> {
    let Some(who) = parse_student_ref(user.trim()) else {
        return Ok(Err(Refusal::Invalid(BAD_USER.to_string())));
    };
    let user = match find_user(db, &who).await? {
        Ok(user) => user,
        Err(refusal) => return Ok(Err(refusal)),
    };
    Ok(Ok(add_user(bot, db, &user, name, tutor).await?))
}

/// Убирает ученика по `students.id` (в отличие от `/delstudent`, где @username или id пользователя).
pub async fn remove_student(db: &Db, student_id: i64) -> Result<Result<Student, Refusal>> {
    let Some(student) = db.student_by_id(student_id).await?.filter(|s| s.active) else {
        return Ok(Err(Refusal::NotFound(STUDENT_GONE)));
    };
    if !db.deactivate_student(student.user_id).await? {
        return Ok(Err(Refusal::NotFound(STUDENT_GONE)));
    }
    Ok(Ok(student))
}

/// Убирает родителя по `parents.id` (в отличие от `/delparent`, где @username или id пользователя).
pub async fn remove_parent(db: &Db, parent_id: i64) -> Result<Result<Parent, Refusal>> {
    let Some(parent) = db.parent_by_id(parent_id).await?.filter(|p| p.active) else {
        return Ok(Err(Refusal::NotFound(PARENT_GONE)));
    };
    if !db.deactivate_parent(parent.user_id).await? {
        return Ok(Err(Refusal::NotFound(PARENT_GONE)));
    }
    Ok(Ok(parent))
}

/// Добавляет ученика без Telegram: вход по нормализованному телефону, пароль один раз.
/// Сообщений в Telegram нет: у такого ученика нет чата с ботом.
pub async fn create_web_student(
    db: &Db,
    name: &str,
    phone: &str,
    note: Option<&str>,
) -> Result<Result<WebStudent, Refusal>> {
    let name = name.trim();
    if name.is_empty() {
        return Ok(Err(Refusal::Invalid(NO_NAME.to_string())));
    }
    let note = note.map(str::trim).filter(|n| !n.is_empty());
    match db.create_web_student(name, note, phone).await? {
        Ok(web) => Ok(Ok(web)),
        Err(WebAccountError::BadPhone) => Ok(Err(Refusal::Invalid(BAD_PHONE.to_string()))),
        Err(WebAccountError::LoginTaken) => Ok(Err(Refusal::Invalid(PHONE_TAKEN.to_string()))),
    }
}

/// Добавляет родителя без Telegram: вход по телефону, пароль один раз. Сообщений в Telegram нет.
pub async fn create_web_parent(db: &Db, name: &str, phone: &str) -> Result<Result<WebParent, Refusal>> {
    let name = name.trim();
    if name.is_empty() {
        return Ok(Err(Refusal::Invalid(NO_PARENT_NAME.to_string())));
    }
    match db.create_web_parent(name, phone).await? {
        Ok(web) => Ok(Ok(web)),
        Err(WebAccountError::BadPhone) => Ok(Err(Refusal::Invalid(BAD_PHONE.to_string()))),
        Err(WebAccountError::LoginTaken) => Ok(Err(Refusal::Invalid(PHONE_TAKEN.to_string()))),
    }
}

/// Новый пароль входа ученика без Telegram; возвращается один раз.
/// Ищет по `students.id`, как `remove_student`.
pub async fn reset_password(db: &Db, student_id: i64) -> Result<Result<String, Refusal>> {
    let Some(student) = db.student_by_id(student_id).await?.filter(|s| s.active) else {
        return Ok(Err(Refusal::NotFound(STUDENT_GONE)));
    };
    match db.reset_web_password(student.user_id).await? {
        Ok(password) => Ok(Ok(password)),
        Err(PasswordResetError::NoAccount) => Ok(Err(Refusal::NotFound(NO_WEB_ACCOUNT))),
        Err(PasswordResetError::Shared) => Ok(Err(Refusal::Locked(SHARED_PASSWORD))),
    }
}

/// Новый пароль входа родителя без Telegram; возвращается один раз. Ищет по `parents.id`.
pub async fn reset_parent_password(db: &Db, parent_id: i64) -> Result<Result<String, Refusal>> {
    let Some(parent) = db.parent_by_id(parent_id).await?.filter(|p| p.active) else {
        return Ok(Err(Refusal::NotFound(PARENT_GONE)));
    };
    match db.reset_web_password(parent.user_id).await? {
        Ok(password) => Ok(Ok(password)),
        Err(PasswordResetError::NoAccount) => Ok(Err(Refusal::NotFound(NO_PARENT_WEB_ACCOUNT))),
        Err(PasswordResetError::Shared) => Ok(Err(Refusal::Locked(SHARED_PASSWORD))),
    }
}

/// Создаёт приглашение со ссылкой.
pub async fn create_invite(
    bot: &Bot,
    config: &Config,
    db: &Db,
    name: &str,
    note: Option<&str>,
) -> Result<Result<NewInvite, Refusal>> {
    let name = name.trim();
    if name.is_empty() {
        return Ok(Err(Refusal::Invalid(NO_NAME.to_string())));
    }
    // Имя бота для ссылки берём у Telegram: так ссылка не устареет при переименовании.
    let me = bot
        .get_me()
        .await
        .map_err(|_| anyhow::anyhow!("Не удалось узнать имя бота"))?;
    Ok(Ok(
        store_invite(config, db, me.username(), name, note, InviteKind::Student).await?
    ))
}

/// Создаёт приглашение для родителя со ссылкой (kind=parent).
pub async fn create_parent_invite(
    bot: &Bot,
    config: &Config,
    db: &Db,
    name: &str,
    note: Option<&str>,
) -> Result<Result<NewInvite, Refusal>> {
    let name = name.trim();
    if name.is_empty() {
        return Ok(Err(Refusal::Invalid(NO_PARENT_NAME.to_string())));
    }
    let me = bot
        .get_me()
        .await
        .map_err(|_| anyhow::anyhow!("Не удалось узнать имя бота"))?;
    Ok(Ok(
        store_invite(config, db, me.username(), name, note, InviteKind::Parent).await?
    ))
}

/// Часть `create_invite` после `get_me`: запись и ссылка. Имя уже обрезано и не пусто.
async fn store_invite(
    config: &Config,
    db: &Db,
    bot_username: &str,
    name: &str,
    note: Option<&str>,
    kind: InviteKind,
) -> Result<NewInvite> {
    let note = note.map(str::trim).filter(|n| !n.is_empty());

    let now = now_utc(config);
    let token = invite::new_token();
    let created = db
        .create_invite(&token, name, note, kind, now, invite::expires_at(now))
        .await
        .context("Не удалось сохранить приглашение")?;
    Ok(NewInvite {
        name: created.name,
        link: invite::link(bot_username, &token),
        expires: config.local(created.expires_at),
        kind,
    })
}

/// Кнопку могли подделать: группа и ученик проверяются заново.
async fn checked(
    db: &Db,
    group_id: i64,
    student_id: i64,
) -> Result<Result<(Group, Student), Refusal>> {
    let Some(group) = db.group_by_id(group_id).await? else {
        return Ok(Err(Refusal::NotFound(GROUP_GONE)));
    };
    let Some(student) = db.student_by_id(student_id).await?.filter(|s| s.active) else {
        return Ok(Err(Refusal::NotFound(STUDENT_GONE)));
    };
    Ok(Ok((group, student)))
}

/// Переключает участие и пишет ученику.
async fn change(
    bot: &Bot,
    config: &Config,
    db: &Db,
    group: &Group,
    student: Student,
) -> Result<Membership> {
    let member = db.toggle_member(group.id, student.id).await?;

    let name = &group.name;
    let message = if member {
        let upcoming: Vec<_> = db
            .student_lessons_from(student.id, now_utc(config))
            .await?
            .into_iter()
            .filter(|l| l.group_id == Some(group.id))
            .map(|l| (l.series_id, config.local(l.starts_at)))
            .collect();
        let summary = upcoming_summary(&upcoming);
        if summary.is_empty() {
            format!("Вас добавили в группу «{name}», ближайших занятий пока нет")
        } else {
            format!("Вас добавили в группу «{name}», ближайшие занятия: {summary}")
        }
    } else {
        format!("Вас убрали из группы «{name}»")
    };
    let delivered = notify::send(bot, student.user_id, message).await;
    Ok(Membership {
        student,
        member,
        delivered,
    })
}

/// Добавляет ученика в группу или убирает и пишет ему об этом.
pub async fn toggle_member(
    bot: &Bot,
    config: &Config,
    db: &Db,
    group_id: i64,
    student_id: i64,
) -> Result<Result<Membership, Refusal>> {
    let (group, student) = match checked(db, group_id, student_id).await? {
        Ok(found) => found,
        Err(refusal) => return Ok(Err(refusal)),
    };
    Ok(Ok(change(bot, config, db, &group, student).await?))
}

/// Ставит ученика в нужное состояние. Если он уже в нём, ничего не меняет и не пишет.
pub async fn set_member(
    bot: &Bot,
    config: &Config,
    db: &Db,
    group_id: i64,
    student_id: i64,
    member: bool,
) -> Result<Result<Membership, Refusal>> {
    let (group, student) = match checked(db, group_id, student_id).await? {
        Ok(found) => found,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let current = db.group_member_ids(group.id).await?.contains(&student.id);
    if current == member {
        // PUT можно повторить, поэтому прежнее состояние ничего не отправляет.
        return Ok(Ok(Membership {
            student,
            member,
            delivered: true,
        }));
    }
    Ok(Ok(change(bot, config, db, &group, student).await?))
}

/// Привязывает (`linked=true`) или отвязывает ученика от родителя. Родитель и ученик
/// должны быть активны; повторное действие ничего не меняет.
pub async fn set_child(
    db: &Db,
    parent_id: i64,
    student_id: i64,
    linked: bool,
) -> Result<Result<(), Refusal>> {
    let Some(parent) = db.parent_by_id(parent_id).await?.filter(|p| p.active) else {
        return Ok(Err(Refusal::NotFound(PARENT_GONE)));
    };
    let Some(_student) = db.student_by_id(student_id).await?.filter(|s| s.active) else {
        return Ok(Err(Refusal::NotFound(STUDENT_GONE)));
    };
    if linked {
        db.link_child(parent.id, student_id).await?;
    } else {
        db.unlink_child(parent.id, student_id).await?;
    }
    Ok(Ok(()))
}

/// Новая заметка репетитора об ученике в ленте. Ученик должен быть активен,
/// текст — непустым после обрезки. Родители ученика получают сообщение о новом
/// комментарии.
pub async fn add_comment(
    bot: &Bot,
    config: &Config,
    db: &Db,
    student_id: i64,
    text: &str,
) -> Result<Result<StudentComment, Refusal>> {
    let Some(student) = db.student_by_id(student_id).await?.filter(|s| s.active) else {
        return Ok(Err(Refusal::NotFound(STUDENT_GONE)));
    };
    let text = text.trim();
    if text.is_empty() {
        return Ok(Err(Refusal::Invalid(NO_COMMENT_TEXT.to_string())));
    }
    let comment = db.add_student_comment(student_id, text, now_utc(config)).await?;
    let notice = format!("💬 {}: новый комментарий репетитора\n{}", student.name, comment.text);
    notify::send_all(bot, &db.parents_of_student(student_id).await?, &notice).await;
    Ok(Ok(comment))
}

/// Разобранная ссылка из `url`: `None` — стереть, `Some` — проверенная ссылка,
/// не разобралась — отказ. `Result` здесь — `anyhow`, поэтому `std::result::Result`.
fn link_value(url: Option<&str>) -> std::result::Result<Option<Url>, Refusal> {
    let Some(text) = url else {
        return Ok(None);
    };
    match parse_link(text) {
        Some(url) => Ok(Some(url)),
        None => Err(Refusal::Invalid(NOT_A_LINK.to_string())),
    }
}

/// Сохраняет или (при `None`) убирает ссылку на трансляцию. Возвращает сохранённую ссылку.
pub async fn set_stream_url(
    db: &Db,
    who: Who,
    url: Option<&str>,
) -> Result<Result<Option<String>, Refusal>> {
    let url = match link_value(url) {
        Ok(url) => url,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if !db
        .set_stream_url(who, url.as_ref().map(Url::as_str))
        .await?
    {
        return Ok(Err(Refusal::NotFound("Ученик или группа не найдены")));
    }
    Ok(Ok(url.map(String::from)))
}

/// Сохраняет или (при `None`) убирает ссылку на доску. Возвращает сохранённую ссылку.
pub async fn set_board_url(
    db: &Db,
    who: Who,
    url: Option<&str>,
) -> Result<Result<Option<String>, Refusal>> {
    let url = match link_value(url) {
        Ok(url) => url,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if !db.set_board_url(who, url.as_ref().map(Url::as_str)).await? {
        return Ok(Err(Refusal::NotFound("Ученик или группа не найдены")));
    }
    Ok(Ok(url.map(String::from)))
}

/// Длительность занятия ученика в целых минутах; `None` возвращает глобальную
/// длительность. Ноль и отрицательные — отказ. Ученика нет — `STUDENT_GONE`.
/// Неактивного ученика длительность тоже касается: видимость решает список, как у цены.
pub async fn set_student_lesson_minutes(
    db: &Db,
    student_id: i64,
    minutes: Option<i64>,
) -> Result<Result<Option<i64>, Refusal>> {
    if minutes.is_some_and(|v| v <= 0) {
        return Ok(Err(Refusal::Invalid(BAD_MINUTES.to_string())));
    }
    if !db.set_student_lesson_minutes(student_id, minutes).await? {
        return Ok(Err(Refusal::NotFound(STUDENT_GONE)));
    }
    Ok(Ok(minutes))
}

/// Длительность занятия группы в целых минутах; `None` возвращает глобальную
/// длительность. Ноль и отрицательные — отказ. Группы нет — `GROUP_GONE`.
pub async fn set_group_lesson_minutes(
    db: &Db,
    group_id: i64,
    minutes: Option<i64>,
) -> Result<Result<Option<i64>, Refusal>> {
    if minutes.is_some_and(|v| v <= 0) {
        return Ok(Err(Refusal::Invalid(BAD_MINUTES.to_string())));
    }
    if !db.set_group_lesson_minutes(group_id, minutes).await? {
        return Ok(Err(Refusal::NotFound(GROUP_GONE)));
    }
    Ok(Ok(minutes))
}

/// Ближайшие занятия группы: «lessons_summary» на каждую серию и на каждое разовое, через «; ».
/// У группы может быть несколько серий, а lessons_summary описывает одну.
fn upcoming_summary(lessons: &[(Option<i64>, NaiveDateTime)]) -> String {
    let mut groups: Vec<(Option<i64>, Vec<NaiveDateTime>)> = Vec::new();
    for &(series, start) in lessons {
        match groups
            .iter_mut()
            .find(|(s, _)| series.is_some() && *s == series)
        {
            Some((_, starts)) => starts.push(start),
            None => groups.push((series, vec![start])),
        }
    }
    groups
        .iter()
        .map(|(_, starts)| text::lessons_summary(starts, &[]))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BehaviorSettings;
    use crate::web::testing;
    use axum::http::{Method, StatusCode};
    use serde_json::json;
    use std::sync::{Arc, Mutex, RwLock};

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("bot-test-people-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    fn config() -> Config {
        Config {
            behavior: RwLock::new(BehaviorSettings::test_default()),
            id: 1,
            database_url: String::new(),
            webapp_url: None,
            site_url: None,
            http_addr: "0.0.0.0:8080".parse().unwrap(),
            webapp_dir: std::path::PathBuf::new(),
            uploads_dir: std::path::PathBuf::new(),
            lesson_file_max_mb: 50,
            fcm_service_account: None,
            trusted_proxies: Vec::new(),
        }
    }

    /// Бот, который никуда не дозвонится: сообщение не доставляется сразу.
    fn bot() -> Bot {
        Bot::new("0:test").set_api_url(Url::parse("http://127.0.0.1:9/").unwrap())
    }

    async fn user(db: &Db, id: i64, username: Option<&str>, name: &str) {
        db.upsert_user(&User {
            id,
            username: username.map(str::to_string),
            name: name.to_string(),
        })
        .await
        .unwrap();
    }

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    #[test]
    fn upcoming_summary_per_series() {
        let a = dt("2026-11-03 17:00");
        let b = dt("2026-11-05 18:00");
        let c = dt("2026-11-10 17:00");
        let d = dt("2026-11-06 12:00");
        assert_eq!(
            upcoming_summary(&[(Some(1), a), (None, b), (None, d), (Some(1), c)]),
            format!(
                "{}; {}; {}",
                text::lessons_summary(&[a, c], &[]),
                text::moment(b),
                text::moment(d)
            )
        );
        assert_eq!(upcoming_summary(&[]), "");
    }

    #[test]
    fn parse_link_accepts_http_and_https_only() {
        assert!(parse_link("https://zoom.us/j/1").is_some());
        assert!(parse_link("  http://example.com/room  ").is_some());
        assert!(parse_link("zoom.us/j/1").is_none());
        assert!(parse_link("ftp://example.com/file").is_none());
        assert!(parse_link("https://zoom.us/j/1 пароль 123").is_none());
        assert!(parse_link("").is_none());
    }

    #[test]
    fn parse_link_rejects_hosts_telegram_cannot_open() {
        assert!(parse_link("https://localhost/room").is_none());
        assert!(parse_link("https://zoom").is_none());
        assert!(parse_link("http://10.0.0.1/room").is_none());
        assert!(parse_link("http://[::1]/room").is_none());
    }

    #[tokio::test]
    async fn add_and_remove_student() {
        let (db, path) = open("students").await;
        let bot = bot();
        user(&db, 1001, Some("ivan"), "Иван Петров").await;

        assert_eq!(
            add_student(&bot, &db, "@nobody", None, "Репетитор")
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid(
                "@nobody ещё не писал боту. Попросите ученика открыть бота и нажать /start, \
                 потом повторите команду"
                    .to_string()
            )
        );
        assert_eq!(
            add_student(&bot, &db, "ivan", None, "Репетитор")
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid("Укажите @username или числовой id".to_string())
        );

        // Синтетический web-id не ищется как Telegram-пользователь, а
        // положительный Telegram id по-прежнему работает.
        let web = create_web_student(&db, "Маша", "+7 999 123-45-67", None)
            .await
            .unwrap()
            .unwrap();
        for id in [web.student.user_id, 0] {
            assert_eq!(
                find_user(&db, &StudentRef::Id(id))
                    .await
                    .unwrap()
                    .unwrap_err(),
                Refusal::Invalid("Укажите @username или числовой id".to_string())
            );
        }
        assert_eq!(
            add_student(&bot, &db, "-1", None, "Репетитор")
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid("Укажите @username или числовой id".to_string())
        );
        assert_eq!(
            find_user(&db, &StudentRef::Id(1001))
                .await
                .unwrap()
                .unwrap()
                .id,
            1001
        );

        let added = add_student(&bot, &db, "@ivan", None, "Репетитор")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(added.student.name, "Иван Петров");
        assert!(!added.delivered);
        assert_eq!(
            added.done_text(),
            "Ученик добавлен: Иван Петров, но сообщение ему не доставлено"
        );

        let again = add_student(&bot, &db, " 1001 ", Some("  Ваня "), "Репетитор")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again.student.id, added.student.id);
        assert_eq!(again.student.name, "Ваня");

        let id = added.student.id;
        let removed = remove_student(&db, id).await.unwrap().unwrap();
        assert_eq!(removed.user_id, 1001);
        for id in [id, id + 100] {
            assert_eq!(
                remove_student(&db, id).await.unwrap().unwrap_err(),
                Refusal::NotFound("Ученика нет в списке")
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn invite_needs_a_name() {
        let (db, path) = open("invite").await;
        let config = config();
        let bot = bot();
        assert_eq!(
            create_invite(&bot, &config, &db, "  ", None)
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid("Укажите имя ученика".to_string())
        );
        assert!(
            create_invite(&bot, &config, &db, "Маша", Some("9 класс"))
                .await
                .is_err()
        );
        let stored = store_invite(&config, &db, "b", "Маша", Some("  9 класс "), InviteKind::Student)
            .await
            .unwrap();
        assert_eq!(stored.name, "Маша");
        assert!(stored.link.starts_with("https://t.me/b?start="));
        let hour = chrono::Duration::hours(1);
        assert!(stored.expires > config.local(now_utc(&config)) + hour);
        let expires = dt("2026-11-03 17:00");
        let invite = NewInvite {
            name: "Маша".into(),
            link: "https://t.me/b?start=t".into(),
            expires,
            kind: InviteKind::Student,
        };
        assert_eq!(
            invite.done_text(),
            format!(
                "Приглашение для ученика «Маша» действует до {}. Перешлите ему ссылку:\n\
                 https://t.me/b?start=t",
                text::moment(expires)
            )
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn membership_set_and_toggle() {
        let (db, path) = open("members").await;
        let config = config();
        let bot = bot();
        user(&db, 1001, None, "Иван").await;
        let s = db.add_student(1001, "Иван", None).await.unwrap().id;
        let g = db.upsert_group("Python").await.unwrap().id;

        let m = set_member(&bot, &config, &db, g, s, true)
            .await
            .unwrap()
            .unwrap();
        assert!(m.member && !m.delivered);
        assert_eq!(db.group_member_ids(g).await.unwrap(), [s]);

        let m = set_member(&bot, &config, &db, g, s, true)
            .await
            .unwrap()
            .unwrap();
        assert!(m.member && m.delivered);
        assert_eq!(db.group_member_ids(g).await.unwrap(), [s]);

        let m = toggle_member(&bot, &config, &db, g, s)
            .await
            .unwrap()
            .unwrap();
        assert!(!m.member && !m.delivered);
        assert_eq!(m.note(), "Убран: Иван\nУченику сообщение не доставлено");
        assert!(db.group_member_ids(g).await.unwrap().is_empty());

        let m = set_member(&bot, &config, &db, g, s, false)
            .await
            .unwrap()
            .unwrap();
        assert!(m.delivered);

        assert_eq!(
            set_member(&bot, &config, &db, g + 100, s, true)
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound("Группы нет в списке")
        );

        db.deactivate_student(1001).await.unwrap();
        assert_eq!(
            set_member(&bot, &config, &db, g, s, true)
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound("Ученика нет в списке")
        );
        assert_eq!(
            toggle_member(&bot, &config, &db, g, s)
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound("Ученика нет в списке")
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn stream_url_validates() {
        let (db, path) = open("stream").await;
        user(&db, 1001, None, "Иван").await;
        let s = Who::Student(db.add_student(1001, "Иван", None).await.unwrap().id);

        assert_eq!(
            set_stream_url(&db, s, Some(" https://zoom.us/j/1 "))
                .await
                .unwrap(),
            Ok(Some("https://zoom.us/j/1".to_string()))
        );
        assert_eq!(
            db.stream_url(s).await.unwrap().as_deref(),
            Some("https://zoom.us/j/1")
        );
        assert_eq!(
            set_stream_url(&db, s, Some("zoom.us/j/1")).await.unwrap(),
            Err(Refusal::Invalid(NOT_A_LINK.to_string()))
        );
        assert_eq!(
            db.stream_url(s).await.unwrap().as_deref(),
            Some("https://zoom.us/j/1")
        );
        assert_eq!(set_stream_url(&db, s, None).await.unwrap(), Ok(None));
        assert_eq!(db.stream_url(s).await.unwrap(), None);
        assert_eq!(
            set_stream_url(&db, Who::Group(999), Some("https://zoom.us/j/1"))
                .await
                .unwrap(),
            Err(Refusal::NotFound("Ученик или группа не найдены"))
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn board_url_validates() {
        let (db, path) = open("board").await;
        user(&db, 1001, None, "Иван").await;
        let s = Who::Student(db.add_student(1001, "Иван", None).await.unwrap().id);

        assert_eq!(
            set_board_url(&db, s, Some(" https://board.example/x "))
                .await
                .unwrap(),
            Ok(Some("https://board.example/x".to_string()))
        );
        assert_eq!(
            db.board_url(s).await.unwrap().as_deref(),
            Some("https://board.example/x")
        );
        assert_eq!(
            set_board_url(&db, s, Some("board.example/x")).await.unwrap(),
            Err(Refusal::Invalid(NOT_A_LINK.to_string()))
        );
        assert_eq!(
            db.board_url(s).await.unwrap().as_deref(),
            Some("https://board.example/x")
        );
        assert_eq!(set_board_url(&db, s, None).await.unwrap(), Ok(None));
        assert_eq!(db.board_url(s).await.unwrap(), None);
        assert_eq!(
            set_board_url(&db, Who::Group(999), Some("https://board.example/x"))
                .await
                .unwrap(),
            Err(Refusal::NotFound("Ученик или группа не найдены"))
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_lesson_minutes_set_and_validated() {
        let (db, path) = open("student-minutes").await;
        user(&db, 1, None, "Иван").await;
        let ivan = db.add_student(1, "Иван", None).await.unwrap();

        // Ноль и отрицательная длительность — отказ, в базе ничего не меняется.
        for minutes in [0, -5] {
            assert_eq!(
                set_student_lesson_minutes(&db, ivan.id, Some(minutes))
                    .await
                    .unwrap()
                    .unwrap_err(),
                Refusal::Invalid(BAD_MINUTES.to_string())
            );
        }
        assert_eq!(
            db.student_by_id(ivan.id).await.unwrap().unwrap().lesson_minutes,
            None
        );
        // Несуществующий ученик.
        assert_eq!(
            set_student_lesson_minutes(&db, 999, Some(90))
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );
        // Установка и очистка.
        assert_eq!(
            set_student_lesson_minutes(&db, ivan.id, Some(90)).await.unwrap().unwrap(),
            Some(90)
        );
        assert_eq!(
            db.student_by_id(ivan.id).await.unwrap().unwrap().lesson_minutes,
            Some(90)
        );
        assert_eq!(
            set_student_lesson_minutes(&db, ivan.id, None).await.unwrap().unwrap(),
            None
        );
        assert_eq!(
            db.student_by_id(ivan.id).await.unwrap().unwrap().lesson_minutes,
            None
        );
        // Неактивного ученика длительность тоже касается: видимость решает список.
        db.deactivate_student(ivan.user_id).await.unwrap();
        assert_eq!(
            set_student_lesson_minutes(&db, ivan.id, Some(45)).await.unwrap().unwrap(),
            Some(45)
        );

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_lesson_minutes_set_and_validated() {
        let (db, path) = open("group-minutes").await;
        let python = db.upsert_group("Python").await.unwrap();

        // Ноль и отрицательная длительность — отказ, в базе ничего не меняется.
        for minutes in [0, -10] {
            assert_eq!(
                set_group_lesson_minutes(&db, python.id, Some(minutes))
                    .await
                    .unwrap()
                    .unwrap_err(),
                Refusal::Invalid(BAD_MINUTES.to_string())
            );
        }
        assert_eq!(
            db.group_by_id(python.id).await.unwrap().unwrap().lesson_minutes,
            None
        );
        // Несуществующая группа.
        assert_eq!(
            set_group_lesson_minutes(&db, 999, Some(45))
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound(GROUP_GONE)
        );
        // Установка и очистка.
        assert_eq!(
            set_group_lesson_minutes(&db, python.id, Some(45)).await.unwrap().unwrap(),
            Some(45)
        );
        assert_eq!(
            db.group_by_id(python.id).await.unwrap().unwrap().lesson_minutes,
            Some(45)
        );
        assert_eq!(
            set_group_lesson_minutes(&db, python.id, None).await.unwrap().unwrap(),
            None
        );
        assert_eq!(
            db.group_by_id(python.id).await.unwrap().unwrap().lesson_minutes,
            None
        );

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn web_student_create_and_refusals() {
        let (db, path) = open("web-create").await;
        assert_eq!(
            create_web_student(&db, "   ", "+7 999 123-45-67", None)
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid("Укажите имя ученика".to_string())
        );
        for phone in ["abc", "123", ""] {
            assert_eq!(
                create_web_student(&db, "Маша", phone, None)
                    .await
                    .unwrap()
                    .unwrap_err(),
                Refusal::Invalid(BAD_PHONE.to_string())
            );
        }
        let web = create_web_student(&db, "  Маша ", "+7 (999) 123-45-67", Some("  9 класс "))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(web.student.name, "Маша");
        assert_eq!(web.student.user_id, -1);
        assert!(web.student.active);
        assert_eq!(web.student.note.as_deref(), Some("9 класс"));
        assert_eq!(web.login, "79991234567");
        assert_eq!(web.password.len(), 10);
        // Тот же номер в форме «8» нормализуется в тот же логин — отказ.
        assert_eq!(
            create_web_student(&db, "Дубль", "89991234567", None)
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid(PHONE_TAKEN.to_string())
        );
        // Пустая заметка не сохраняется; второй синтетический id — -2.
        let second = create_web_student(&db, "Петя", "+7 999 000-00-00", Some("   "))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.student.user_id, -2);
        assert_eq!(second.student.note, None);
        assert_eq!(
            db.login_by_user_id(-1).await.unwrap().as_deref(),
            Some("79991234567")
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn reset_password_needs_web_account() {
        let (db, path) = open("web-reset").await;
        assert_eq!(
            reset_password(&db, 999).await.unwrap().unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );
        // Ученик только через Telegram: входа по паролю нет.
        user(&db, 1001, Some("ivan"), "Иван").await;
        let telegram = db.add_student(1001, "Иван", None).await.unwrap();
        assert_eq!(
            reset_password(&db, telegram.id).await.unwrap().unwrap_err(),
            Refusal::NotFound(NO_WEB_ACCOUNT)
        );
        let web = create_web_student(&db, "Маша", "+7 999 123-45-67", None)
            .await
            .unwrap()
            .unwrap();
        let fresh = reset_password(&db, web.student.id).await.unwrap().unwrap();
        assert_eq!(fresh.len(), 10);
        assert_ne!(fresh, web.password);
        // В базе теперь хеш нового пароля: старый не подходит.
        let (_, hash, _) = db.web_account_by_login(&web.login).await.unwrap().unwrap();
        assert!(crate::web_account::verify_password(&fresh, &hash));
        assert!(!crate::web_account::verify_password(&web.password, &hash));
        // Деактивированный ученик: сброс недоступен, логин остаётся занятым навсегда.
        db.deactivate_student(web.student.user_id).await.unwrap();
        assert_eq!(
            reset_password(&db, web.student.id)
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );
        assert_eq!(
            create_web_student(&db, "Снова", "+7 999 123-45-67", None)
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid(PHONE_TAKEN.to_string())
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn parent_invite_kind_and_name() {
        let (db, path) = open("parent-invite").await;
        let config = config();
        let bot = bot();
        assert_eq!(
            create_parent_invite(&bot, &config, &db, "  ", None)
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid("Укажите имя родителя".to_string())
        );
        assert!(
            create_parent_invite(&bot, &config, &db, "Ольга", Some("мама Маши"))
                .await
                .is_err()
        );
        let stored = store_invite(
            &config,
            &db,
            "b",
            "Ольга",
            Some("  мама Маши "),
            InviteKind::Parent,
        )
        .await
        .unwrap();
        assert_eq!(stored.name, "Ольга");
        assert_eq!(stored.kind, InviteKind::Parent);
        assert!(stored.link.starts_with("https://t.me/b?start="));
        assert!(
            stored
                .done_text()
                .contains("Приглашение для родителя «Ольга»")
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn web_parent_create_and_refusals() {
        let (db, path) = open("web-parent-create").await;
        assert_eq!(
            create_web_parent(&db, "   ", "+7 999 123-45-67")
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid("Укажите имя родителя".to_string())
        );
        for phone in ["abc", "123", ""] {
            assert_eq!(
                create_web_parent(&db, "Ольга", phone)
                    .await
                    .unwrap()
                    .unwrap_err(),
                Refusal::Invalid(BAD_PHONE.to_string())
            );
        }
        let web = create_web_parent(&db, "  Ольга ", "+7 (999) 123-45-67")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(web.parent.name, "Ольга");
        assert_eq!(web.parent.user_id, -1);
        assert!(web.parent.active);
        assert_eq!(web.login, "79991234567");
        assert_eq!(web.password.len(), 10);
        // Тот же номер в форме «8» нормализуется в тот же логин — отказ.
        assert_eq!(
            create_web_parent(&db, "Дубль", "89991234567")
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid(PHONE_TAKEN.to_string())
        );
        // Второй синтетический id — -2.
        let second = create_web_parent(&db, "Пётр", "+7 999 000-00-00")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.parent.user_id, -2);
        assert_eq!(
            db.login_by_user_id(-1).await.unwrap().as_deref(),
            Some("79991234567")
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn reset_parent_password_needs_web_account() {
        let (db, path) = open("web-parent-reset").await;
        assert_eq!(
            reset_parent_password(&db, 999).await.unwrap().unwrap_err(),
            Refusal::NotFound(PARENT_GONE)
        );
        // Родитель только через Telegram: входа по паролю нет.
        let telegram = testing::parent(&db, 1001, "Ольга").await;
        assert_eq!(
            reset_parent_password(&db, telegram.id)
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound(NO_PARENT_WEB_ACCOUNT)
        );
        let web = create_web_parent(&db, "Ольга", "+7 999 123-45-67")
            .await
            .unwrap()
            .unwrap();
        let fresh = reset_parent_password(&db, web.parent.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fresh.len(), 10);
        assert_ne!(fresh, web.password);
        // В базе теперь хеш нового пароля: старый не подходит.
        let (_, hash, _) = db.web_account_by_login(&web.login).await.unwrap().unwrap();
        assert!(crate::web_account::verify_password(&fresh, &hash));
        assert!(!crate::web_account::verify_password(&web.password, &hash));
        // Деактивированный родитель: сброс недоступен, логин остаётся занятым навсегда.
        db.deactivate_parent(web.parent.user_id).await.unwrap();
        assert_eq!(
            reset_parent_password(&db, web.parent.id)
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound(PARENT_GONE)
        );
        assert_eq!(
            create_web_parent(&db, "Снова", "+7 999 123-45-67")
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid(PHONE_TAKEN.to_string())
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn remove_parent_and_set_child() {
        let (db, path) = open("parent-children").await;
        let web = create_web_parent(&db, "Ольга", "+7 999 123-45-67")
            .await
            .unwrap()
            .unwrap();
        let pid = web.parent.id;
        let student = testing::student(&db, 42, "Маша").await;
        let sid = student.id;

        set_child(&db, pid, sid, true).await.unwrap().unwrap();
        let children = db.children_of_parent(pid).await.unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].name, "Маша");
        // Повторная привязка и отвязка ничего не меняют.
        set_child(&db, pid, sid, true).await.unwrap().unwrap();
        set_child(&db, pid, sid, false).await.unwrap().unwrap();
        assert!(db.children_of_parent(pid).await.unwrap().is_empty());
        set_child(&db, pid, sid, false).await.unwrap().unwrap();

        // Несуществующие родитель и ученик.
        assert_eq!(
            set_child(&db, pid + 100, sid, true)
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound(PARENT_GONE)
        );
        assert_eq!(
            set_child(&db, pid, sid + 100, true)
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );
        // Неактивный ученик.
        db.deactivate_student(student.user_id).await.unwrap();
        assert_eq!(
            set_child(&db, pid, sid, true).await.unwrap().unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );

        let removed = remove_parent(&db, pid).await.unwrap().unwrap();
        assert_eq!(removed.id, pid);
        for id in [pid, pid + 100] {
            assert_eq!(
                remove_parent(&db, id).await.unwrap().unwrap_err(),
                Refusal::NotFound(PARENT_GONE)
            );
        }
        // Убранный (неактивный) родитель: привязка недоступна.
        assert_eq!(
            set_child(&db, pid, sid, true).await.unwrap().unwrap_err(),
            Refusal::NotFound(PARENT_GONE)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn add_comment_checks() {
        let (db, path) = open("comments").await;
        let sid = testing::student(&db, 42, "Иван").await.id;

        let comment = add_comment(&bot(), &config(), &db, sid, "  Хорошо работает  ")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(comment.text, "Хорошо работает");
        assert_eq!(comment.student_id, sid);
        for text in ["   ", ""] {
            assert_eq!(
                add_comment(&bot(), &config(), &db, sid, text)
                    .await
                    .unwrap()
                    .unwrap_err(),
                Refusal::Invalid("Укажите текст комментария".to_string())
            );
        }
        assert_eq!(
            add_comment(&bot(), &config(), &db, sid + 100, "Текст")
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );
        db.deactivate_student(42).await.unwrap();
        assert_eq!(
            add_comment(&bot(), &config(), &db, sid, "Текст")
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn comment_notifies_parents() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app =
            testing::app_with_api("comment-notify", testing::send_stub(log.clone()).await).await;
        let state = &app.state;
        let ivan = testing::student(&state.db, 42, "Иван").await;
        let olga = testing::parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let web = state
            .db
            .create_web_parent("Павел", "+7 999 111-22-33")
            .await
            .unwrap()
            .unwrap();
        state.db.link_child(web.parent.id, ivan.id).await.unwrap();
        let uri = format!("/api/students/{}/comments", ivan.id);

        // Новый комментарий: сообщение только Telegram-родителю, текст после обрезки.
        let (status, body) = testing::call(
            &app.router,
            Method::POST,
            &uri,
            Some(testing::TUTOR_ID),
            Some(json!({"text": "  Хорошо работает  "})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(
            testing::sent(&log),
            vec![(55, "💬 Иван: новый комментарий репетитора\nХорошо работает".to_string())]
        );

        // Удаление комментария: без уведомления.
        log.lock().unwrap().clear();
        let cid = body["id"].as_i64().unwrap();
        let (status, _) = testing::call(
            &app.router,
            Method::DELETE,
            &format!("/api/comments/{cid}"),
            Some(testing::TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(testing::sent(&log).is_empty());

        // Пустой текст: отказ, без уведомления.
        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &uri,
            Some(testing::TUTOR_ID),
            Some(json!({"text": "   "})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(testing::sent(&log).is_empty());
    }
}
