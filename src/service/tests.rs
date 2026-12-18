//! Тесты: библиотека, назначения со снимками, сдачи с автопроверкой,
//! проверка репетитором и файлы ответов. Экранов здесь нет.

use super::{Refusal, now_utc, people, target};
use crate::config::Config;
use crate::db::Db;
use crate::models::{
    AssignmentIdentity, AttemptRefusal, Student, SubmissionStatus, Test, TestAssignment,
    TestSubmission, TestUpload, Who,
};
use crate::{notify, storage, text};
use anyhow::Result;
use serde_json::Value;
use teloxide::{
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup, WebAppInfo},
};

/// Вопрос с выбором: одиночный или множественный.
const CHOICE_TYPES: [&str; 2] = ["radiogroup", "checkbox"];
/// Типы элементов, которые собирает конструктор.
const ELEMENT_TYPES: [&str; 5] = ["radiogroup", "checkbox", "comment", "file", "text"];

/// Итог назначения: строки на учеников и дошли ли уведомления.
pub struct Assigned {
    pub assignments: Vec<TestAssignment>,
    pub delivered: bool,
}

/// Элемент опроса из JSON конструктора.
struct Element<'a> {
    name: &'a str,
    kind: &'a str,
    title: &'a str,
    required: bool,
    choices: Vec<&'a str>,
    explanation: Option<&'a Value>,
}

/// Разбирает SurveyJS JSON конструктора в плоский список элементов.
/// Структуру проверяет `validate_test`, здесь только извлечение.
fn elements(json: &Value) -> Vec<Element<'_>> {
    let mut out = Vec::new();
    let Some(pages) = json.get("pages").and_then(Value::as_array) else {
        return out;
    };
    for page in pages {
        let Some(items) = page.get("elements").and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            let (Some(name), Some(kind), Some(title)) = (
                item.get("name").and_then(Value::as_str),
                item.get("type").and_then(Value::as_str),
                item.get("title").and_then(Value::as_str),
            ) else {
                continue;
            };
            let choices = item
                .get("choices")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|c| c.get("value").and_then(Value::as_str))
                        .collect()
                })
                .unwrap_or_default();
            out.push(Element {
                name,
                kind,
                title,
                required: item.get("isRequired").and_then(Value::as_bool) == Some(true),
                choices,
                explanation: item.get("explanation"),
            });
        }
    }
    out
}

/// Сколько вопросов в тесте: файлы-приложения не считаем.
pub fn question_count(json: &Value) -> i64 {
    elements(json)
        .iter()
        .filter(|e| e.kind != "file")
        .count() as i64
}

/// Убирает пояснения из JSON опроса: до сдачи ученик их не видит.
/// Форма та же, что у `elements()`: плоские `pages[].elements[]`.
/// Без свойства или с неверной формой — ничего не делает.
pub fn strip_explanations(json: &mut Value) {
    let Some(pages) = json.get_mut("pages").and_then(Value::as_array_mut) else {
        return;
    };
    for page in pages {
        let Some(items) = page.get_mut("elements").and_then(Value::as_array_mut) else {
            continue;
        };
        for item in items {
            if let Some(obj) = item.as_object_mut() {
                obj.remove("explanation");
            }
        }
    }
}

/// Ключ только вопросов с точным ответом (`text`): для показа ученику и родителю
/// после сдачи. Пустой объект, если таких вопросов нет.
pub fn typed_key(json: &Value, key: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for item in elements(json) {
        if item.kind != "text" {
            continue;
        }
        if let Some(value) = key.get(item.name) {
            out.insert(item.name.to_string(), value.clone());
        }
    }
    Value::Object(out)
}

/// Проверяет JSON конструктора и ключ правильных ответов.
/// Ошибки — `Refusal::Invalid` с текстом для репетитора.
pub fn validate_test(json: &Value, answers: &Value) -> Result<(), Refusal> {
    let bad = |text: String| Refusal::Invalid(text);
    let items = elements(json);
    if items.is_empty() || question_count(json) == 0 {
        return Err(bad("Добавьте хотя бы один вопрос".into()));
    }
    let mut names: Vec<&str> = Vec::new();
    for item in &items {
        if !ELEMENT_TYPES.contains(&item.kind) {
            return Err(bad(format!("Неизвестный тип вопроса: {}", item.kind)));
        }
        if item.name.is_empty() || item.title.trim().is_empty() {
            return Err(bad("У каждого вопроса должны быть имя и текст".into()));
        }
        if names.contains(&item.name) {
            return Err(bad(format!("Имя вопроса повторяется: {}", item.name)));
        }
        names.push(item.name);
        // Пояснение необязательно; если есть — только текст (тип элемента не важен).
        if item.explanation.is_some_and(|v| !v.is_string()) {
            return Err(bad(format!(
                "Пояснение вопроса «{}» должно быть текстом",
                item.title
            )));
        }
        if CHOICE_TYPES.contains(&item.kind) {
            if item.choices.len() < 2 {
                return Err(bad(format!(
                    "У вопроса «{}» должно быть не меньше двух вариантов ответа",
                    item.title
                )));
            }
            let mut values: Vec<&str> = Vec::new();
            for value in &item.choices {
                if value.is_empty() || values.contains(value) {
                    return Err(bad(format!(
                        "Варианты ответа вопроса «{}» пусты или повторяются",
                        item.title
                    )));
                }
                values.push(value);
            }
        }
        if item.kind == "file" {
            // Файл — приложение к текстовому вопросу: имя «qN_file».
            let base = item.name.strip_suffix("_file").unwrap_or("");
            if !items.iter().any(|e| e.kind == "comment" && e.name == base) {
                return Err(bad(format!(
                    "Файл «{}» должен быть приложением к текстовому вопросу",
                    item.name
                )));
            }
        }
    }
    // Ключ: ровно вопросы с выбором и точным ответом; у выбора — значения из вариантов.
    let Some(key) = answers.as_object() else {
        return Err(bad("Правильные ответы должны быть объектом".into()));
    };
    for item in &items {
        if item.kind == "text" {
            // Точный ответ: непустая строка; пробелы значимы, храним как есть.
            let ok = key
                .get(item.name)
                .and_then(Value::as_str)
                .is_some_and(|v| !v.trim().is_empty());
            if !ok {
                return Err(bad(format!(
                    "Укажите правильный ответ вопроса «{}»",
                    item.title
                )));
            }
            continue;
        }
        if !CHOICE_TYPES.contains(&item.kind) {
            continue;
        }
        let Some(value) = key.get(item.name) else {
            return Err(bad(format!(
                "Отметьте правильный ответ у вопроса «{}»",
                item.title
            )));
        };
        let ok = match item.kind {
            "radiogroup" => value
                .as_str()
                .is_some_and(|v| item.choices.contains(&v)),
            _ => value.as_array().is_some_and(|list| {
                !list.is_empty()
                    && list.iter().all(|v| {
                        v.as_str().is_some_and(|v| item.choices.contains(&v))
                    })
                    && {
                        let mut uniq: Vec<&Value> = Vec::new();
                        list.iter().all(|v| {
                            if uniq.contains(&v) {
                                false
                            } else {
                                uniq.push(v);
                                true
                            }
                        })
                    }
            }),
        };
        if !ok {
            return Err(bad(format!(
                "Правильный ответ вопроса «{}» не из его вариантов",
                item.title
            )));
        }
    }
    for name in key.keys() {
        if !items.iter().any(|e| e.name == name && (CHOICE_TYPES.contains(&e.kind) || e.kind == "text")) {
            return Err(bad(format!("Лишний ключ в правильных ответах: {name}")));
        }
    }
    Ok(())
}

/// Проверяет данные сдачи: обязательные вопросы, допустимые значения.
/// Файлы проверяются отдельно (`check_files`): им нужна база.
fn validate_data(json: &Value, data: &Value) -> Result<(), Refusal> {
    let bad = |text: String| Refusal::Invalid(text);
    let Some(data) = data.as_object() else {
        return Err(bad("Ответы должны быть объектом".into()));
    };
    let items = elements(json);
    for name in data.keys() {
        if !items.iter().any(|e| e.name == name) {
            return Err(bad(format!("Неизвестный вопрос: {name}")));
        }
    }
    let mut missing: Vec<&str> = Vec::new();
    for item in &items {
        let value = data.get(item.name);
        let filled = match item.kind {
            "radiogroup" => value
                .and_then(Value::as_str)
                .is_some_and(|v| item.choices.contains(&v)),
            "checkbox" => value.and_then(Value::as_array).is_some_and(|list| {
                !list.is_empty()
                    && list
                        .iter()
                        .all(|v| v.as_str().is_some_and(|v| item.choices.contains(&v)))
            }),
            "comment" | "text" => value
                .and_then(Value::as_str)
                .is_some_and(|v| !v.trim().is_empty()),
            // Файл не обязателен; значение проверяет check_files.
            _ => true,
        };
        if item.required && !filled {
            missing.push(item.title);
        }
        // Необязательный вопрос с мусорным значением тоже не принимаем.
        if value.is_some() && !filled && item.kind != "file" {
            return Err(bad(format!("Неверный ответ на вопрос «{}»", item.title)));
        }
    }
    if !missing.is_empty() {
        return Err(bad(format!(
            "Ответьте на вопросы: {}",
            missing.iter().map(|t| format!("«{t}»")).collect::<Vec<_>>().join(", ")
        )));
    }
    Ok(())
}

/// Проверяет черновик паузы: объект SurveyJS с известными именами вопросов.
/// Ответы могут быть неполными — ученик сохраняет то, что успел ввести.
fn validate_draft(json: &Value, data: &Value) -> Result<(), Refusal> {
    let bad = |text: String| Refusal::Invalid(text);
    let Some(data) = data.as_object() else {
        return Err(bad("Ответы должны быть объектом".into()));
    };
    let items = elements(json);
    for name in data.keys() {
        if !items.iter().any(|e| e.name == name) {
            return Err(bad(format!("Неизвестный вопрос: {name}")));
        }
    }
    Ok(())
}

/// Автопроверка вопросов с выбором и точным ответом: одиночный — равенство,
/// множественный — равенство множеств, точный — посимвольное равенство строк.
/// Текстовые вопросы (`comment`) и файлы не считаются. `None`, если автоматически
/// проверять нечего.
pub fn auto_grade(json: &Value, key: &Value, data: &Value) -> (Option<i64>, Option<i64>) {
    let mut total = 0i64;
    let mut score = 0i64;
    for item in elements(json) {
        if !CHOICE_TYPES.contains(&item.kind) && item.kind != "text" {
            continue;
        }
        total += 1;
        let correct = key.get(item.name);
        let given = data.get(item.name);
        let right = match item.kind {
            "radiogroup" => correct == given,
            "text" => correct
                .and_then(Value::as_str)
                .is_some_and(|c| given.and_then(Value::as_str) == Some(c)),
            _ => {
                let set = |v: Option<&Value>| {
                    let mut list: Vec<String> = v
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    list.sort();
                    list.dedup();
                    list
                };
                set(correct) == set(given) && !set(correct).is_empty()
            }
        };
        if right {
            score += 1;
        }
    }
    if total == 0 {
        (None, None)
    } else {
        (Some(score), Some(total))
    }
}

/// Создаёт тест в библиотеке.
pub async fn create(
    config: &Config,
    db: &Db,
    title: &str,
    json: &Value,
    answers: &Value,
    allow_retakes: bool,
    pausable: bool,
) -> Result<Result<Test, Refusal>> {
    let title = title.trim();
    if title.is_empty() {
        return Ok(Err(Refusal::Invalid("Укажите название теста".into())));
    }
    if let Err(refusal) = validate_test(json, answers) {
        return Ok(Err(refusal));
    }
    let test = db
        .create_test(
            title,
            &json.to_string(),
            &answers.to_string(),
            allow_retakes,
            pausable,
            now_utc(config),
        )
        .await?;
    Ok(Ok(test))
}

/// Обновляет библиотечный тест; выданные назначения хранят свои снимки.
pub async fn update(
    db: &Db,
    id: i64,
    title: &str,
    json: &Value,
    answers: &Value,
    allow_retakes: bool,
    pausable: bool,
) -> Result<Result<(), Refusal>> {
    if db.test_by_id(id).await?.is_none() {
        return Ok(Err(Refusal::NotFound("Тест не найден")));
    }
    let title = title.trim();
    if title.is_empty() {
        return Ok(Err(Refusal::Invalid("Укажите название теста".into())));
    }
    if let Err(refusal) = validate_test(json, answers) {
        return Ok(Err(refusal));
    }
    db.update_test(
        id,
        title,
        &json.to_string(),
        &answers.to_string(),
        allow_retakes,
        pausable,
    )
    .await?;
    Ok(Ok(()))
}

/// Удаляет тест, если он никому не назначен.
pub async fn delete(db: &Db, id: i64) -> Result<Result<(), Refusal>> {
    if db.test_by_id(id).await?.is_none() {
        return Ok(Err(Refusal::NotFound("Тест не найден")));
    }
    if db.test_assignment_count(id).await? > 0 {
        return Ok(Err(Refusal::Locked("Тест назначен ученикам")));
    }
    db.delete_test(id).await?;
    Ok(Ok(()))
}

/// Назначает тест ученику или группе (группа раскрывается в строки на участников).
/// `student_ids` для группы — явный выбор участников; `None` — все активные.
pub async fn assign(
    bot: &Bot,
    config: &Config,
    db: &Db,
    test_id: i64,
    who: Who,
    lesson_id: Option<i64>,
    student_ids: Option<Vec<i64>>,
) -> Result<Result<Assigned, Refusal>> {
    let Some(test) = db.test_by_id(test_id).await? else {
        return Ok(Err(Refusal::NotFound("Тест не найден")));
    };
    let Some(target) = target(db, who).await? else {
        return Ok(Err(Refusal::NotFound(match who {
            Who::Student(_) => people::STUDENT_GONE,
            Who::Group(_) => people::GROUP_GONE,
        })));
    };
    // Ученики назначения: активные участники цели.
    let active = db.active_students().await?;
    let mut students: Vec<Student> = match (&target, who) {
        (super::Target::Student(student), _) => vec![student.clone()],
        (super::Target::Group(group), _) => {
            let members = db.group_member_ids(group.id).await?;
            active
                .into_iter()
                .filter(|s| members.contains(&s.id))
                .collect()
        }
    };
    if let Some(ids) = student_ids {
        if ids.is_empty() {
            return Ok(Err(Refusal::Invalid("Выберите хотя бы одного ученика".into())));
        }
        let known: Vec<i64> = students.iter().map(|s| s.id).collect();
        if ids.iter().any(|id| !known.contains(id)) {
            return Ok(Err(Refusal::Invalid(
                "Среди выбранных есть не участник группы или неактивный ученик".into(),
            )));
        }
        students.retain(|s| ids.contains(&s.id));
    }
    if students.is_empty() {
        return Ok(Err(Refusal::Invalid("Выберите хотя бы одного ученика".into())));
    }
    // Урок, если указан, должен принадлежать той же цели и не быть отменённым.
    let mut lesson_moment = None;
    if let Some(lesson_id) = lesson_id {
        let Some(lesson) = db.lesson(lesson_id).await? else {
            return Ok(Err(Refusal::NotFound("Урок не найден")));
        };
        let owns = match who {
            Who::Student(id) => lesson.student_id == Some(id),
            Who::Group(id) => lesson.group_id == Some(id),
        };
        if !owns {
            return Ok(Err(Refusal::Invalid(
                "Урок не принадлежит выбранным ученикам".into(),
            )));
        }
        if lesson.status == crate::models::LessonStatus::Cancelled {
            return Ok(Err(Refusal::Locked("Урок отменён")));
        }
        lesson_moment = Some(text::moment(config.local(lesson.starts_at)));
    }
    let ids: Vec<i64> = students.iter().map(|s| s.id).collect();
    let assignments = db
        .assign_test(
            test_id,
            &ids,
            lesson_id,
            &test.json,
            &test.answers,
            now_utc(config),
        )
        .await?;
    // Уведомление каждому: недошедшее только логируется, назначение уже сохранено.
    let text = match lesson_moment {
        Some(moment) => format!("🧪 К уроку {moment} назначен тест «{}»", test.title),
        None => format!("🧪 Назначен тест «{}»", test.title),
    };
    let mut delivered = true;
    for (student, assignment) in students.iter().zip(&assignments) {
        let keyboard = test_button(config, assignment.id);
        delivered &= match keyboard {
            Some(keyboard) => {
                notify::send_with(bot, student.user_id, text.clone(), keyboard).await
            }
            None => notify::send(bot, student.user_id, text.clone()).await,
        };
    }
    Ok(Ok(Assigned {
        assignments,
        delivered,
    }))
}

/// Кнопка «Открыть тест» с глубокой ссылкой в веб-приложение; без WEBAPP_URL кнопки нет.
fn test_button(config: &Config, assignment_id: i64) -> Option<InlineKeyboardMarkup> {
    let base = config.webapp_url.as_ref()?;
    let link = format!(
        "{}#/test/{assignment_id}",
        base.as_str().trim_end_matches('/')
    );
    let url = url::Url::parse(&link).ok()?;
    Some(InlineKeyboardMarkup::new([vec![
        InlineKeyboardButton::web_app("🧪 Открыть тест", WebAppInfo { url }),
    ]]))
}

/// Можно ли сейчас сдавать/загружать файлы по назначению.
fn attempt_open(test_retakes: bool, latest: Option<&TestSubmission>) -> Result<(), Refusal> {
    match latest {
        None => Ok(()),
        Some(_) if !test_retakes => Err(Refusal::Locked("Тест уже сдан")),
        Some(submission) if submission.status == SubmissionStatus::Reviewed => {
            Err(Refusal::Locked("Тест уже проверен"))
        }
        Some(_) => Ok(()),
    }
}

/// Текст отказа атомарной проверки паузы, продолжения и сдачи.
fn attempt_refusal(cause: AttemptRefusal) -> Refusal {
    match cause {
        AttemptRefusal::NotPausable => Refusal::Locked("Этот тест нельзя приостановить"),
        AttemptRefusal::Paused => Refusal::Locked("Тест на паузе: сначала продолжите"),
        AttemptRefusal::Closed => Refusal::Locked("Тест уже сдан"),
        AttemptRefusal::Reviewed => Refusal::Locked("Тест уже проверен"),
        AttemptRefusal::Changed => Refusal::Locked("Тест изменился: обновите страницу"),
        AttemptRefusal::Missing => Refusal::NotFound("Тест не найден"),
    }
}

/// Назначение ученика; чужое выглядит как несуществующее.
async fn own_assignment(
    db: &Db,
    student: &Student,
    assignment_id: i64,
) -> Result<Option<TestAssignment>> {
    Ok(db
        .assignment(assignment_id)
        .await?
        .filter(|a| a.student_id == student.id))
}

/// Пауза: сохраняет ответы и скрывает вопросы. Проверку версии, флага паузы
/// и закрытой попытки делает база под одним write-lock.
pub async fn pause(
    config: &Config,
    db: &Db,
    student: &Student,
    assignment_id: i64,
    identity: AssignmentIdentity,
    answers: Value,
    version: i64,
) -> Result<Result<(TestAssignment, bool), Refusal>> {
    let Some(assignment) = own_assignment(db, student, assignment_id).await? else {
        return Ok(Err(Refusal::NotFound("Тест не найден")));
    };
    // id назначения переиспользуется после удаления: снимок другой строки
    // выглядит как исчезнувшее назначение, а не как правка этой попытки.
    if !identity.matches(&assignment) {
        return Ok(Err(Refusal::NotFound("Тест не найден")));
    }
    // Устаревшая вкладка узнаёт о конфликте версии до проверки ответов:
    // её черновик описывает уже не то состояние, которое на сервере.
    if version != assignment.attempt_version {
        return Ok(Err(attempt_refusal(AttemptRefusal::Changed)));
    }
    let json: Value = serde_json::from_str(&assignment.json)
        .map_err(|_| anyhow::anyhow!("снимок теста повреждён"))?;
    if let Err(refusal) = validate_draft(&json, &answers) {
        return Ok(Err(refusal));
    }
    let result = db
        .pause_attempt(
            assignment_id,
            student.id,
            identity,
            &answers.to_string(),
            version,
            now_utc(config),
        )
        .await?;
    Ok(result.map_err(attempt_refusal))
}

/// Продолжение после паузы: черновик ответов сохраняется до сдачи.
pub async fn resume(
    db: &Db,
    student: &Student,
    assignment_id: i64,
    identity: AssignmentIdentity,
    version: i64,
) -> Result<Result<(TestAssignment, bool), Refusal>> {
    let Some(assignment) = own_assignment(db, student, assignment_id).await? else {
        return Ok(Err(Refusal::NotFound("Тест не найден")));
    };
    if !identity.matches(&assignment) {
        return Ok(Err(Refusal::NotFound("Тест не найден")));
    }
    let result = db
        .resume_attempt(assignment_id, student.id, identity, version)
        .await?;
    Ok(result.map_err(attempt_refusal))
}

/// Проверяет файлы в ответах: ссылки должны вести на загрузки этого назначения.
async fn check_files(
    db: &Db,
    json: &Value,
    data: &Value,
    assignment_id: i64,
) -> Result<Result<(), Refusal>> {
    let bad = |text: String| Refusal::Invalid(text);
    let Some(data) = data.as_object() else {
        return Ok(Ok(()));
    };
    for item in elements(json) {
        if item.kind != "file" {
            continue;
        }
        let Some(list) = data.get(item.name).and_then(Value::as_array) else {
            continue;
        };
        for entry in list {
            let Some(content) = entry.get("content").and_then(Value::as_str) else {
                return Ok(Err(bad("Файл ответа должен ссылаться на загрузку".into())));
            };
            let Some(id) = content.strip_prefix("/api/uploads/").and_then(|s| s.parse::<i64>().ok())
            else {
                return Ok(Err(bad("Неверная ссылка на файл ответа".into())));
            };
            match db.upload(id).await? {
                Some(upload) if upload.assignment_id == assignment_id => {}
                _ => return Ok(Err(bad("Файл ответа не принадлежит этому тесту".into()))),
            }
        }
    }
    Ok(Ok(()))
}

/// Сдача теста: проверка обязательных вопросов, автопроверка выбора и точных
/// ответов, запись.
/// Родители ученика получают сообщение о сдаче.
pub async fn submit(
    bot: &Bot,
    config: &Config,
    db: &Db,
    student: &Student,
    assignment_id: i64,
    identity: Option<AssignmentIdentity>,
    data: Value,
    version: Option<i64>,
) -> Result<Result<TestSubmission, Refusal>> {
    let Some(assignment) = own_assignment(db, student, assignment_id).await? else {
        return Ok(Err(Refusal::NotFound("Тест не найден")));
    };
    // Новый клиент присылает снимок строки; старый обходится прочитанной
    // здесь и всё равно защищает запись от удаления/пересоздания ниже.
    let identity = match identity {
        Some(identity) if !identity.matches(&assignment) => {
            return Ok(Err(Refusal::NotFound("Тест не найден")));
        }
        Some(identity) => identity,
        None => assignment.identity(),
    };
    let Some(test) = db.test_by_id(assignment.test_id).await? else {
        return Ok(Err(Refusal::NotFound("Тест не найден")));
    };
    let latest = db.latest_submission(assignment_id).await?;
    if let Err(refusal) = attempt_open(test.allow_retakes, latest.as_ref()) {
        return Ok(Err(refusal));
    }
    if assignment.paused_at.is_some() {
        return Ok(Err(Refusal::Locked("Тест на паузе: сначала продолжите")));
    }
    // Конфликт версии важнее ошибок в ответах: устаревшая вкладка не должна
    // получать 422 о данных, которых уже нет в актуальной попытке.
    if let Some(expected) = version {
        if expected != assignment.attempt_version {
            return Ok(Err(attempt_refusal(AttemptRefusal::Changed)));
        }
    }
    let json: Value = serde_json::from_str(&assignment.json)
        .map_err(|_| anyhow::anyhow!("снимок теста повреждён"))?;
    let key: Value = serde_json::from_str(&assignment.answers)
        .map_err(|_| anyhow::anyhow!("снимок теста повреждён"))?;
    if let Err(refusal) = validate_data(&json, &data) {
        return Ok(Err(refusal));
    }
    if let Err(refusal) = check_files(db, &json, &data, assignment_id).await? {
        return Ok(Err(refusal));
    }
    let (auto_score, auto_total) = auto_grade(&json, &key, &data);
    let submission = db
        .submit_attempt(
            assignment_id,
            student.id,
            identity,
            &data.to_string(),
            auto_score,
            auto_total,
            version,
            now_utc(config),
        )
        .await?;
    let submission = match submission {
        Ok(submission) => submission,
        Err(refusal) => return Ok(Err(attempt_refusal(refusal))),
    };
    // Родителям — сообщение о сдаче; недошедшее только логируется.
    let notice = format!("🧪 {} сдал тест «{}»", student.name, test.title);
    notify::send_all(bot, &db.parents_of_student(student.id).await?, &notice).await;
    Ok(Ok(submission))
}

/// Проверка репетитора: оценка и комментарий последней сдачи, уведомление ученику
/// и родителям ученика.
pub async fn review(
    bot: &Bot,
    config: &Config,
    db: &Db,
    assignment_id: i64,
    grade: &str,
    comment: Option<&str>,
) -> Result<Result<TestSubmission, Refusal>> {
    let Some(assignment) = db.assignment(assignment_id).await? else {
        return Ok(Err(Refusal::NotFound("Назначение не найдено")));
    };
    let Some(submission) = db.latest_submission(assignment_id).await? else {
        return Ok(Err(Refusal::NotFound("Ученик ещё не сдал тест")));
    };
    let grade = grade.trim();
    if grade.is_empty() {
        return Ok(Err(Refusal::Invalid("Укажите оценку".into())));
    }
    let comment = comment.map(str::trim).filter(|c| !c.is_empty());
    db.review_submission(submission.id, grade, comment, now_utc(config))
        .await?;
    let reviewed = db
        .latest_submission(assignment_id)
        .await?
        .expect("сдача только что проверена");
    let Some(student) = db.student_by_id(assignment.student_id).await? else {
        return Ok(Ok(reviewed));
    };
    let title = db
        .test_by_id(assignment.test_id)
        .await?
        .map(|t| t.title)
        .unwrap_or_default();
    let mut text = format!("🧪 Тест «{title}» проверен: {grade}");
    if let Some(comment) = comment {
        text.push_str(&format!("\nКомментарий: {comment}"));
    }
    match test_button(config, assignment_id) {
        Some(keyboard) => {
            notify::send_with(bot, student.user_id, text, keyboard).await;
        }
        None => {
            notify::send(bot, student.user_id, text).await;
        }
    }
    // Родителям — оценка и комментарий с именем ученика, без кнопки.
    let mut parent_text = format!("🧪 {} — тест «{title}» проверен: {grade}", student.name);
    if let Some(comment) = comment {
        parent_text.push_str(&format!("\nКомментарий: {comment}"));
    }
    notify::send_all(
        bot,
        &db.parents_of_student(assignment.student_id).await?,
        &parent_text,
    )
    .await;
    Ok(Ok(reviewed))
}

/// Снимает назначение, если по нему ещё не было сдач. Файлы без сдачи удаляются с диска.
pub async fn unassign(config: &Config, db: &Db, assignment_id: i64) -> Result<Result<(), Refusal>> {
    if db.assignment(assignment_id).await?.is_none() {
        return Ok(Err(Refusal::NotFound("Назначение не найдено")));
    }
    if db.submission_count(assignment_id).await? > 0 {
        return Ok(Err(Refusal::Locked("Тест уже сдан")));
    }
    for upload in db.uploads_for_assignment(assignment_id).await? {
        storage::remove(&config.uploads_dir, &upload.path).await?;
    }
    db.delete_assignment(assignment_id).await?;
    Ok(Ok(()))
}

/// Загрузка файла ответа: проверка назначения, вопроса, типа и размера, запись на диск.
pub async fn upload(
    config: &Config,
    db: &Db,
    student: &Student,
    assignment_id: i64,
    identity: Option<AssignmentIdentity>,
    question: &str,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<Result<TestUpload, Refusal>> {
    let Some(assignment) = own_assignment(db, student, assignment_id).await? else {
        return Ok(Err(Refusal::NotFound("Тест не найден")));
    };
    // Старый клиент не присылает снимок строки: берём прочитанный здесь,
    // чтобы запись всё равно не попала в пересозданное назначение.
    let identity = match identity {
        Some(identity) if !identity.matches(&assignment) => {
            return Ok(Err(Refusal::NotFound("Тест не найден")));
        }
        Some(identity) => identity,
        None => assignment.identity(),
    };
    let Some(test) = db.test_by_id(assignment.test_id).await? else {
        return Ok(Err(Refusal::NotFound("Тест не найден")));
    };
    let latest = db.latest_submission(assignment_id).await?;
    if let Err(refusal) = attempt_open(test.allow_retakes, latest.as_ref()) {
        return Ok(Err(refusal));
    }
    if assignment.paused_at.is_some() {
        return Ok(Err(Refusal::Locked("Тест на паузе: сначала продолжите")));
    }
    let json: Value = serde_json::from_str(&assignment.json)
        .map_err(|_| anyhow::anyhow!("снимок теста повреждён"))?;
    if !elements(&json).iter().any(|e| e.kind == "file" && e.name == question) {
        return Ok(Err(Refusal::Invalid("Неизвестный вопрос для файла".into())));
    }
    if !storage::allowed_mime(mime) {
        return Ok(Err(Refusal::Invalid(storage::BAD_TYPE.into())));
    }
    if bytes.len() > storage::MAX_SIZE {
        return Ok(Err(Refusal::Invalid(storage::TOO_BIG.into())));
    }
    let filename = filename.trim();
    let filename = if filename.is_empty() { "файл" } else { filename };
    let stored = storage::save(&config.uploads_dir, bytes).await?;
    let result = db
        .add_attempt_upload(
            assignment_id,
            student.id,
            identity,
            question,
            filename,
            mime,
            stored.size as i64,
            &stored.name,
            now_utc(config),
        )
        .await;
    let upload = match result {
        Ok(Ok(upload)) => upload,
        Ok(Err(refusal)) => {
            // Файл уже на диске: отказ базы не должен оставить его без строки.
            if let Err(err) = storage::remove(&config.uploads_dir, &stored.name).await {
                log::warn!("Не удалось удалить файл отклонённой загрузки: {err:#}");
            }
            return Ok(Err(attempt_refusal(refusal)));
        }
        Err(err) => {
            if let Err(cleanup) = storage::remove(&config.uploads_dir, &stored.name).await {
                log::warn!("Не удалось удалить файл неудавшейся загрузки: {cleanup:#}");
            }
            return Err(err);
        }
    };
    Ok(Ok(upload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BehaviorSettings;
    use crate::models::User;
    use serde_json::json;
    use std::sync::RwLock;

    /// Тест из трёх вопросов: одиночный, множественный, текст с файлом.
    fn survey() -> Value {
        json!({
            "pages": [{"name": "page1", "elements": [
                {"type": "radiogroup", "name": "q1", "title": "Столица?", "isRequired": true,
                 "choices": [{"value": "a", "text": "Париж"}, {"value": "b", "text": "Лондон"}]},
                {"type": "checkbox", "name": "q2", "title": "Чётные?", "isRequired": true,
                 "choices": [{"value": "a", "text": "2"}, {"value": "b", "text": "3"},
                             {"value": "c", "text": "4"}]},
                {"type": "comment", "name": "q3", "title": "Решение", "isRequired": true},
                {"type": "file", "name": "q3_file", "title": "Файл"}
            ]}]
        })
    }

    fn key() -> Value {
        json!({"q1": "a", "q2": ["a", "c"]})
    }

    fn data() -> Value {
        json!({"q1": "a", "q2": ["c", "a"], "q3": "Моё решение"})
    }

    /// Тест с точным ответом: одиночный выбор + точный ответ.
    fn typed_survey() -> Value {
        json!({
            "pages": [{"name": "page1", "elements": [
                {"type": "radiogroup", "name": "q1", "title": "Столица?", "isRequired": true,
                 "choices": [{"value": "a", "text": "Париж"}, {"value": "b", "text": "Лондон"}]},
                {"type": "text", "name": "q2", "title": "Корень уравнения?", "isRequired": true}
            ]}]
        })
    }

    #[test]
    fn validate_accepts_builder_shape() {
        assert_eq!(validate_test(&survey(), &key()), Ok(()));
        assert_eq!(question_count(&survey()), 3);
    }

    #[test]
    fn validate_rejects_bad_shapes() {
        // Пустой тест.
        assert!(validate_test(&json!({"pages": []}), &json!({})).is_err());
        assert!(validate_test(&json!({}), &json!({})).is_err());
        // Нет правильного ответа.
        assert!(validate_test(&survey(), &json!({"q1": "a"})).is_err());
        // Правильный ответ не из вариантов.
        assert!(validate_test(&survey(), &json!({"q1": "z", "q2": ["a"]})).is_err());
        // Лишний ключ.
        assert!(validate_test(&survey(), &json!({"q1": "a", "q2": ["a"], "q3": "x"})).is_err());
        // Пустой множественный ответ.
        assert!(validate_test(&survey(), &json!({"q1": "a", "q2": []})).is_err());
        // Повтор в правильных ответах.
        assert!(validate_test(&survey(), &json!({"q1": "a", "q2": ["a", "a"]})).is_err());
        // Один вариант ответа.
        let mut few = survey();
        few["pages"][0]["elements"][0]["choices"] = json!([{"value": "a", "text": "Париж"}]);
        assert!(validate_test(&few, &key()).is_err());
        // Файл без текстового вопроса.
        let mut orphan = survey();
        orphan["pages"][0]["elements"][3]["name"] = json!("q9_file");
        assert!(validate_test(&orphan, &key()).is_err());
        // Повторяющееся имя.
        let mut dup = survey();
        dup["pages"][0]["elements"][1]["name"] = json!("q1");
        assert!(validate_test(&dup, &key()).is_err());
    }

    #[test]
    fn validate_accepts_explanations() {
        // Тест без пояснений по-прежнему валиден.
        assert_eq!(validate_test(&survey(), &key()), Ok(()));
        // Строковые пояснения допустимы, пустая строка тоже.
        let mut with = survey();
        with["pages"][0]["elements"][0]["explanation"] = json!("Париж — столица Франции.");
        with["pages"][0]["elements"][1]["explanation"] = json!("2 и 4 — чётные.");
        with["pages"][0]["elements"][2]["explanation"] = json!("");
        // Файл: строковое пояснение допустимо — вырезка и экран результата его не покажут.
        with["pages"][0]["elements"][3]["explanation"] = json!("Приложите решение.");
        assert_eq!(validate_test(&with, &key()), Ok(()));
    }

    #[test]
    fn validate_rejects_non_string_explanation() {
        // Любое нестроковое значение, включая null, отклоняется с точным текстом.
        for value in [json!(42), json!(true), json!(null), json!(["a"]), json!({"x": 1})] {
            let mut s = survey();
            s["pages"][0]["elements"][0]["explanation"] = value;
            assert_eq!(
                validate_test(&s, &key()),
                Err(Refusal::Invalid(
                    "Пояснение вопроса «Столица?» должно быть текстом".into()
                ))
            );
        }
    }

    #[test]
    fn strip_explanations_removes_only_explanations() {
        let mut json = json!({
            "title": "Тест",
            "pages": [
                {"name": "page1", "elements": [
                    {"type": "radiogroup", "name": "q1", "title": "Столица?", "isRequired": true,
                     "choices": [{"value": "a", "text": "Париж"}],
                     "explanation": "Париж — столица Франции."},
                    {"type": "comment", "name": "q2", "title": "Решение"}
                ]},
                {"name": "page2", "elements": [
                    {"type": "checkbox", "name": "q3", "title": "Чётные?",
                     "choices": [{"value": "a", "text": "2"}], "explanation": "2 — чётное."},
                    {"type": "file", "name": "q3_file", "title": "Файл",
                     "explanation": "Приложите решение."}
                ]}
            ]
        });
        strip_explanations(&mut json);
        // Ожидаемый JSON написан отдельно: убраны только пояснения, всё остальное на месте.
        assert_eq!(json, json!({
            "title": "Тест",
            "pages": [
                {"name": "page1", "elements": [
                    {"type": "radiogroup", "name": "q1", "title": "Столица?", "isRequired": true,
                     "choices": [{"value": "a", "text": "Париж"}]},
                    {"type": "comment", "name": "q2", "title": "Решение"}
                ]},
                {"name": "page2", "elements": [
                    {"type": "checkbox", "name": "q3", "title": "Чётные?",
                     "choices": [{"value": "a", "text": "2"}]},
                    {"type": "file", "name": "q3_file", "title": "Файл"}
                ]}
            ]
        }));
    }

    #[test]
    fn strip_explanations_noop_when_absent() {
        // Без свойства ничего не меняется.
        let mut s = survey();
        strip_explanations(&mut s);
        assert_eq!(s, survey());
        // Неверная форма — без паники и изменений.
        for shape in [
            json!({}),
            json!({"pages": []}),
            json!({"pages": "x"}),
            json!({"pages": [{}]}),
            json!({"pages": [{"elements": "x"}]}),
            json!({"pages": [{"elements": [1, "x"]}]}),
        ] {
            let mut s = shape.clone();
            strip_explanations(&mut s);
            assert_eq!(s, shape);
        }
    }

    #[test]
    fn grading_single_and_sets() {
        // Всё верно: порядок множественного ответа не важен.
        assert_eq!(auto_grade(&survey(), &key(), &data()), (Some(2), Some(2)));
        // Ошибка в обоих.
        let wrong = json!({"q1": "b", "q2": ["a"], "q3": "x"});
        assert_eq!(auto_grade(&survey(), &key(), &wrong), (Some(0), Some(2)));
        // Лишний вариант во множественном — не засчитывается.
        let extra = json!({"q1": "a", "q2": ["a", "b", "c"], "q3": "x"});
        assert_eq!(auto_grade(&survey(), &key(), &extra), (Some(1), Some(2)));
        // Повтор варианта не спасает и не мешает.
        let dup = json!({"q1": "a", "q2": ["a", "a", "c"], "q3": "x"});
        assert_eq!(auto_grade(&survey(), &key(), &dup), (Some(2), Some(2)));
        // Только текстовые вопросы: автопроверки нет.
        let text_only = json!({"pages": [{"elements": [
            {"type": "comment", "name": "q1", "title": "Эссе"}
        ]}]});
        assert_eq!(
            auto_grade(&text_only, &json!({}), &json!({"q1": "текст"})),
            (None, None)
        );
    }

    #[test]
    fn data_validation() {
        assert_eq!(validate_data(&survey(), &data()), Ok(()));
        // Пропущен обязательный вопрос.
        let missing = json!({"q1": "a", "q2": ["a"]});
        assert!(validate_data(&survey(), &missing).is_err());
        // Пустой текст.
        let empty = json!({"q1": "a", "q2": ["a"], "q3": "   "});
        assert!(validate_data(&survey(), &empty).is_err());
        // Неверное значение выбора.
        let bad = json!({"q1": "z", "q2": ["a"], "q3": "x"});
        assert!(validate_data(&survey(), &bad).is_err());
        // Неизвестный вопрос.
        let unknown = json!({"q1": "a", "q2": ["a"], "q3": "x", "q9": 1});
        assert!(validate_data(&survey(), &unknown).is_err());
        // Файл не обязателен.
        let no_file = data();
        assert_eq!(validate_data(&survey(), &no_file), Ok(()));
    }

    #[test]
    fn validate_typed_key() {
        // Ключ покрывает выбор и точный ответ; пробелы в ключе допустимы.
        assert_eq!(
            validate_test(&typed_survey(), &json!({"q1": "a", "q2": "12,5"})),
            Ok(())
        );
        assert_eq!(question_count(&typed_survey()), 2);
        assert_eq!(
            validate_test(&typed_survey(), &json!({"q1": "a", "q2": " 12,5 "})),
            Ok(())
        );
        // Нет ключа, пустая или пробельная строка, нестроковое значение — отказ.
        let bad = Refusal::Invalid("Укажите правильный ответ вопроса «Корень уравнения?»".into());
        assert_eq!(validate_test(&typed_survey(), &json!({"q1": "a"})), Err(bad.clone()));
        for value in [json!(""), json!("   "), json!(42), json!(["12,5"]), json!(null)] {
            assert_eq!(
                validate_test(&typed_survey(), &json!({"q1": "a", "q2": value})),
                Err(bad.clone())
            );
        }
        // Тест только из точных вопросов валиден.
        let text_only = json!({"pages": [{"elements": [
            {"type": "text", "name": "q1", "title": "Ответ?"}
        ]}]});
        assert_eq!(validate_test(&text_only, &json!({"q1": "42"})), Ok(()));
        // Лишний ключ по-прежнему отклоняется.
        assert_eq!(
            validate_test(&typed_survey(), &json!({"q1": "a", "q2": "12,5", "q9": "x"})),
            Err(Refusal::Invalid("Лишний ключ в правильных ответах: q9".into()))
        );
    }

    #[test]
    fn grading_typed_strict() {
        let key = json!({"q1": "a", "q2": "12,5"});
        // Точное совпадение: 2 из 2.
        assert_eq!(
            auto_grade(&typed_survey(), &key, &json!({"q1": "a", "q2": "12,5"})),
            (Some(2), Some(2))
        );
        // Краевые пробелы и другой символ — ошибка, но вопрос считается.
        for value in [json!("12,5 "), json!(" 12,5"), json!("12.5")] {
            assert_eq!(
                auto_grade(&typed_survey(), &key, &json!({"q1": "a", "q2": value})),
                (Some(1), Some(2))
            );
        }
        // Регистр значим.
        assert_eq!(
            auto_grade(
                &typed_survey(),
                &json!({"q1": "a", "q2": "ОГЭ"}),
                &json!({"q1": "a", "q2": "огэ"})
            ),
            (Some(1), Some(2))
        );
        // Внутренние пробелы значимы.
        assert_eq!(
            auto_grade(
                &typed_survey(),
                &json!({"q1": "a", "q2": "a  b"}),
                &json!({"q1": "a", "q2": "a b"})
            ),
            (Some(1), Some(2))
        );
        // Пропущенный точный ответ — ошибка, но входит в итог.
        assert_eq!(
            auto_grade(&typed_survey(), &key, &json!({"q1": "a"})),
            (Some(1), Some(2))
        );
        // Только точные вопросы: автопроверка есть, не (None, None).
        let text_only = json!({"pages": [{"elements": [
            {"type": "text", "name": "q1", "title": "Ответ?"}
        ]}]});
        let text_key = json!({"q1": "42"});
        assert_eq!(
            auto_grade(&text_only, &text_key, &json!({"q1": "42"})),
            (Some(1), Some(1))
        );
        assert_eq!(
            auto_grade(&text_only, &text_key, &json!({"q1": "43"})),
            (Some(0), Some(1))
        );
    }

    #[test]
    fn data_validation_typed() {
        // Сырые пробелы в ответе ученика допустимы.
        assert_eq!(
            validate_data(&typed_survey(), &json!({"q1": "a", "q2": " 12,5 "})),
            Ok(())
        );
        // Только пробелы — значение есть, но пустое: отказ как у comment.
        assert_eq!(
            validate_data(&typed_survey(), &json!({"q1": "a", "q2": "   "})),
            Err(Refusal::Invalid("Неверный ответ на вопрос «Корень уравнения?»".into()))
        );
        // Пропущенный обязательный вопрос — просьба ответить.
        assert_eq!(
            validate_data(&typed_survey(), &json!({"q1": "a"})),
            Err(Refusal::Invalid("Ответьте на вопросы: «Корень уравнения?»".into()))
        );
        // Нестроковое значение отклоняется.
        assert_eq!(
            validate_data(&typed_survey(), &json!({"q1": "a", "q2": 42})),
            Err(Refusal::Invalid("Неверный ответ на вопрос «Корень уравнения?»".into()))
        );
    }

    #[test]
    fn typed_key_only_text_entries() {
        // Только точные вопросы, значение как есть; ключ выбора не попадает.
        assert_eq!(
            typed_key(&typed_survey(), &json!({"q1": "a", "q2": " 12,5 "})),
            json!({"q2": " 12,5 "})
        );
        // В тесте без точных вопросов — пустой объект.
        assert_eq!(typed_key(&survey(), &key()), json!({}));
    }

    #[test]
    fn attempt_rules() {
        let submitted = TestSubmission {
            id: 1,
            assignment_id: 1,
            answers: "{}".into(),
            auto_score: None,
            auto_total: None,
            grade: None,
            comment: None,
            status: SubmissionStatus::Submitted,
            submitted_at: chrono::Utc::now(),
            reviewed_at: None,
        };
        let reviewed = TestSubmission {
            status: SubmissionStatus::Reviewed,
            ..submitted.clone()
        };
        assert_eq!(attempt_open(false, None), Ok(()));
        assert_eq!(attempt_open(true, None), Ok(()));
        assert_eq!(attempt_open(false, Some(&submitted)), Err(Refusal::Locked("Тест уже сдан")));
        assert_eq!(attempt_open(true, Some(&submitted)), Ok(()));
        assert_eq!(attempt_open(true, Some(&reviewed)), Err(Refusal::Locked("Тест уже проверен")));
        assert_eq!(attempt_open(false, Some(&reviewed)), Err(Refusal::Locked("Тест уже сдан")));
    }

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "bot-test-service-tests-{name}-{}.db",
            std::process::id()
        ));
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
            uploads_dir: std::env::temp_dir().join(format!(
                "bot-test-service-tests-uploads-{}",
                std::process::id()
            )),
            lesson_file_max_mb: 50,
            fcm_service_account: None,
            trusted_proxies: Vec::new(),
        }
    }

    /// Бот, который никуда не дозвонится.
    fn bot() -> Bot {
        Bot::new("0:test").set_api_url(url::Url::parse("http://127.0.0.1:9/").unwrap())
    }

    async fn student(db: &Db, id: i64, name: &str) -> Student {
        db.upsert_user(&User {
            id,
            username: None,
            name: name.to_string(),
        })
        .await
        .unwrap();
        db.add_student(id, name, None).await.unwrap()
    }

    #[tokio::test]
    async fn assign_group_expands_and_notifies() {
        let (db, path) = open("assign").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
        let _gone = student(&db, 3, "Сидор").await;
        let group = db.upsert_group("Python").await.unwrap();
        db.toggle_member(group.id, ivan.id).await.unwrap();
        db.toggle_member(group.id, petr.id).await.unwrap();
        let test = create(&config, &db, "Контрольная", &survey(), &key(), false, false)
            .await
            .unwrap()
            .ok()
            .unwrap();

        // Группа: всем активным участникам по строке.
        let assigned = assign(&bot, &config, &db, test.id, Who::Group(group.id), None, None)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(assigned.assignments.len(), 2);
        assert!(!assigned.delivered); // бот недостижим, но назначение сохранено
        assert_eq!(db.test_assignment_count(test.id).await.unwrap(), 2);

        // Явный выбор участника.
        let one = assign(
            &bot,
            &config,
            &db,
            test.id,
            Who::Group(group.id),
            None,
            Some(vec![petr.id]),
        )
        .await
        .unwrap()
        .ok()
        .unwrap();
        assert_eq!(one.assignments.len(), 1);
        assert_eq!(one.assignments[0].student_id, petr.id);

        // Не участник группы и пустой выбор — отказ.
        let stranger = assign(
            &bot,
            &config,
            &db,
            test.id,
            Who::Group(group.id),
            None,
            Some(vec![3]),
        )
        .await
        .unwrap();
        assert!(stranger.is_err());
        let empty = assign(
            &bot,
            &config,
            &db,
            test.id,
            Who::Group(group.id),
            None,
            Some(vec![]),
        )
        .await
        .unwrap();
        assert!(empty.is_err());

        // Несуществующие тест и ученик.
        assert_eq!(
            assign(&bot, &config, &db, test.id + 100, Who::Student(ivan.id), None, None)
                .await
                .unwrap()
                .err(),
            Some(Refusal::NotFound("Тест не найден"))
        );
        assert_eq!(
            assign(&bot, &config, &db, test.id, Who::Student(999), None, None)
                .await
                .unwrap()
                .err(),
            Some(Refusal::NotFound(people::STUDENT_GONE))
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn submit_grades_and_enforces_attempts() {
        let (db, path) = open("submit").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
        let test = create(&config, &db, "Контрольная", &survey(), &key(), false, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let assigned = db
            .assign_test(test.id, &[ivan.id], None, &test.json, &test.answers, now_utc(&config))
            .await
            .unwrap();
        let id = assigned[0].id;

        // Чужое назначение как несуществующее.
        assert_eq!(
            submit(&bot(), &config, &db, &petr, id, None, data(), None).await.unwrap().err(),
            Some(Refusal::NotFound("Тест не найден"))
        );
        // Обязательные вопросы проверяются.
        assert!(
            submit(&bot(), &config, &db, &ivan, id, None, json!({"q1": "a"}), None)
                .await
                .unwrap()
                .is_err()
        );
        // Верная сдача: автопроверка 2 из 2.
        let submission = submit(&bot(), &config, &db, &ivan, id, None, data(), None)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(submission.auto_score, Some(2));
        assert_eq!(submission.auto_total, Some(2));
        assert_eq!(submission.status, SubmissionStatus::Submitted);
        // Одна попытка: повторная сдача запрещена.
        assert_eq!(
            submit(&bot(), &config, &db, &ivan, id, None, data(), None).await.unwrap().err(),
            Some(Refusal::Locked("Тест уже сдан"))
        );

        // Повторные сдачи: можно, пока не проверено.
        let retakes = create(&config, &db, "С пересдачей", &survey(), &key(), true, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let assigned = db
            .assign_test(
                retakes.id,
                &[ivan.id],
                None,
                &retakes.json,
                &retakes.answers,
                now_utc(&config),
            )
            .await
            .unwrap();
        let rid = assigned[0].id;
        submit(&bot(), &config, &db, &ivan, rid, None, data(), None).await.unwrap().ok().unwrap();
        let wrong = json!({"q1": "b", "q2": ["a"], "q3": "Другое решение"});
        let second = submit(&bot(), &config, &db, &ivan, rid, None, wrong, None)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(second.auto_score, Some(0));
        assert_eq!(db.submission_count(rid).await.unwrap(), 2);
        // Проверка закрывает пересдачи.
        review(&bot(), &config, &db, rid, "4", None)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            submit(&bot(), &config, &db, &ivan, rid, None, data(), None).await.unwrap().err(),
            Some(Refusal::Locked("Тест уже проверен"))
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn pause_resume_flow() {
        let (db, path) = open("pause").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;

        // Тест без паузы: новая пауза запрещена.
        let plain = create(&config, &db, "Без паузы", &survey(), &key(), false, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let plain_id = db
            .assign_test(plain.id, &[ivan.id], None, &plain.json, &plain.answers, now_utc(&config))
            .await
            .unwrap()[0]
            .id;
        let plain_identity = db.assignment(plain_id).await.unwrap().unwrap().identity();
        assert_eq!(
            pause(&config, &db, &ivan, plain_id, plain_identity, json!({}), 0)
                .await
                .unwrap()
                .err(),
            Some(Refusal::Locked("Этот тест нельзя приостановить"))
        );

        let test = create(&config, &db, "С паузой", &survey(), &key(), true, true)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let id = db
            .assign_test(test.id, &[ivan.id], None, &test.json, &test.answers, now_utc(&config))
            .await
            .unwrap()[0]
            .id;
        let identity = db.assignment(id).await.unwrap().unwrap().identity();

        // Чужое назначение выглядит отсутствующим.
        assert_eq!(
            pause(&config, &db, &petr, id, identity.clone(), json!({}), 0)
                .await
                .unwrap()
                .err(),
            Some(Refusal::NotFound("Тест не найден"))
        );
        assert_eq!(
            resume(&db, &petr, id, identity.clone(), 0).await.unwrap().err(),
            Some(Refusal::NotFound("Тест не найден"))
        );

        // Метка другой строки с тем же id — тоже исчезнувшее назначение.
        let stale = AssignmentIdentity {
            token: format!("{}-stale", identity.token),
        };
        assert_eq!(
            pause(&config, &db, &ivan, id, stale.clone(), json!({}), 0).await.unwrap().err(),
            Some(Refusal::NotFound("Тест не найден"))
        );
        assert_eq!(
            resume(&db, &ivan, id, stale.clone(), 0).await.unwrap().err(),
            Some(Refusal::NotFound("Тест не найден"))
        );

        // Черновик — объект с известными именами; неполный набор допустим.
        assert_eq!(
            pause(&config, &db, &ivan, id, identity.clone(), json!(["a"]), 0)
                .await
                .unwrap()
                .err(),
            Some(Refusal::Invalid("Ответы должны быть объектом".into()))
        );
        assert_eq!(
            pause(&config, &db, &ivan, id, identity.clone(), json!({"q9": "a"}), 0)
                .await
                .unwrap()
                .err(),
            Some(Refusal::Invalid("Неизвестный вопрос: q9".into()))
        );

        let (paused, raw) = pause(&config, &db, &ivan, id, identity.clone(), json!({"q1": "a"}), 0)
            .await
            .unwrap()
            .unwrap();
        assert!(raw);
        assert_eq!(paused.attempt_version, 1);
        assert_eq!(paused.draft.as_deref(), Some("{\"q1\":\"a\"}"));
        assert!(paused.paused_at.is_some());
        // Устаревшая версия важнее проверки ответов: 409, а не 422.
        assert_eq!(
            pause(&config, &db, &ivan, id, identity.clone(), json!(["a"]), 0)
                .await
                .unwrap()
                .err(),
            Some(Refusal::Locked("Тест изменился: обновите страницу"))
        );

        // Флаг снят, пока тест на паузе: продолжение работает, новая пауза — нет.
        assert!(
            db.update_test(test.id, &test.title, &test.json, &test.answers, true, false)
                .await
                .unwrap()
        );
        let stored = db.assignment(id).await.unwrap().unwrap();
        assert!(stored.paused_at.is_some());
        let (resumed, raw) = resume(&db, &ivan, id, identity.clone(), 1).await.unwrap().unwrap();
        assert!(!raw);
        assert_eq!(resumed.paused_at, None);
        assert_eq!(resumed.draft.as_deref(), Some("{\"q1\":\"a\"}"));
        assert_eq!(resumed.attempt_version, 2);
        assert_eq!(
            pause(&config, &db, &ivan, id, identity.clone(), json!({"q1": "b"}), 2)
                .await
                .unwrap()
                .err(),
            Some(Refusal::Locked("Этот тест нельзя приостановить"))
        );
        // Текущая версия на активной попытке — no-op; старая — отказ.
        let (active, _) = resume(&db, &ivan, id, identity.clone(), 2).await.unwrap().unwrap();
        assert_eq!(active.attempt_version, 2);
        assert_eq!(active.paused_at, None);
        assert_eq!(
            resume(&db, &ivan, id, identity.clone(), 1).await.unwrap().err(),
            Some(Refusal::Locked("Тест изменился: обновите страницу"))
        );

        // Вернуть флаг и снова поставить паузу: сдача на паузе запрещена.
        assert!(
            db.update_test(test.id, &test.title, &test.json, &test.answers, true, true)
                .await
                .unwrap()
        );
        let (paused, _) = pause(&config, &db, &ivan, id, identity.clone(), json!({"q1": "b"}), 2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(paused.attempt_version, 3);
        assert_eq!(
            submit(&bot(), &config, &db, &ivan, id, None, data(), Some(3))
                .await
                .unwrap()
                .err(),
            Some(Refusal::Locked("Тест на паузе: сначала продолжите"))
        );
        // Продолжение сохраняет черновик; сдача с текущей версией чистит его.
        let (resumed, _) = resume(&db, &ivan, id, identity.clone(), 3).await.unwrap().unwrap();
        assert_eq!(resumed.attempt_version, 4);
        assert_eq!(resumed.draft.as_deref(), Some("{\"q1\":\"b\"}"));
        let submission = submit(&bot(), &config, &db, &ivan, id, None, data(), Some(4))
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(submission.status, SubmissionStatus::Submitted);
        let stored = db.assignment(id).await.unwrap().unwrap();
        assert_eq!(stored.draft, None);
        assert_eq!(stored.paused_at, None);
        assert_eq!(stored.attempt_version, 5);
        // Устаревшая версия сдачи даёт 409 даже с неверными ответами.
        assert_eq!(
            submit(&bot(), &config, &db, &ivan, id, None, json!(["a"]), Some(4))
                .await
                .unwrap()
                .err(),
            Some(Refusal::Locked("Тест изменился: обновите страницу"))
        );
        // Пересдача начинается без черновика; пауза с устаревшей версией — отказ.
        assert_eq!(
            pause(&config, &db, &ivan, id, identity.clone(), json!({}), 4)
                .await
                .unwrap()
                .err(),
            Some(Refusal::Locked("Тест изменился: обновите страницу"))
        );

        // Пауза во время пересдачи, затем проверка: продолжение закрыто.
        let (paused, _) = pause(&config, &db, &ivan, id, identity.clone(), json!({"q1": "c"}), 5)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(paused.attempt_version, 6);
        assert_eq!(paused.draft.as_deref(), Some("{\"q1\":\"c\"}"));
        review(&bot(), &config, &db, id, "5", None)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            resume(&db, &ivan, id, identity.clone(), 6).await.unwrap().err(),
            Some(Refusal::Locked("Тест уже проверен"))
        );
        assert_eq!(
            submit(&bot(), &config, &db, &ivan, id, None, data(), Some(6))
                .await
                .unwrap()
                .err(),
            Some(Refusal::Locked("Тест уже проверен"))
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn submit_grades_typed() {
        let (db, path) = open("submit-typed").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let test = create(
            &config,
            &db,
            "Точный",
            &typed_survey(),
            &json!({"q1": "a", "q2": "12,5"}),
            true,
            false,
        )
        .await
        .unwrap()
        .ok()
        .unwrap();
        let assigned = db
            .assign_test(test.id, &[ivan.id], None, &test.json, &test.answers, now_utc(&config))
            .await
            .unwrap();
        let id = assigned[0].id;

        // Точная сдача: автопроверка 2 из 2.
        let submission = submit(
            &bot(),
            &config,
            &db,
            &ivan,
            id,
            None,
            json!({"q1": "a", "q2": "12,5"}),
            None,
        )
        .await
        .unwrap()
        .ok()
        .unwrap();
        assert_eq!(submission.auto_score, Some(2));
        assert_eq!(submission.auto_total, Some(2));
        // Пересдача с краевым пробелом: точный ответ неверен, 1 из 2.
        let second = submit(
            &bot(),
            &config,
            &db,
            &ivan,
            id,
            None,
            json!({"q1": "a", "q2": "12,5 "}),
            None,
        )
        .await
        .unwrap()
        .ok()
        .unwrap();
        assert_eq!(second.auto_score, Some(1));
        assert_eq!(second.auto_total, Some(2));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn review_and_unassign() {
        let (db, path) = open("review").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let test = create(&config, &db, "Контрольная", &survey(), &key(), false, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let assigned = db
            .assign_test(test.id, &[ivan.id], None, &test.json, &test.answers, now_utc(&config))
            .await
            .unwrap();
        let id = assigned[0].id;

        // Проверять нечего, оценка пуста.
        assert_eq!(
            review(&bot, &config, &db, id, "5", None).await.unwrap().err(),
            Some(Refusal::NotFound("Ученик ещё не сдал тест"))
        );
        submit(&bot, &config, &db, &ivan, id, None, data(), None).await.unwrap().ok().unwrap();
        assert!(review(&bot, &config, &db, id, "  ", None).await.unwrap().is_err());
        let reviewed = review(&bot, &config, &db, id, "5", Some("Отлично"))
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(reviewed.status, SubmissionStatus::Reviewed);
        assert_eq!(reviewed.grade.as_deref(), Some("5"));
        assert_eq!(reviewed.comment.as_deref(), Some("Отлично"));

        // Снято можно только без сдач.
        assert_eq!(
            unassign(&config, &db, id).await.unwrap().err(),
            Some(Refusal::Locked("Тест уже сдан"))
        );
        let fresh = db
            .assign_test(test.id, &[ivan.id], None, &test.json, &test.answers, now_utc(&config))
            .await
            .unwrap();
        unassign(&config, &db, fresh[0].id).await.unwrap().ok().unwrap();
        assert!(db.assignment(fresh[0].id).await.unwrap().is_none());
        assert_eq!(
            unassign(&config, &db, fresh[0].id).await.unwrap().err(),
            Some(Refusal::NotFound("Назначение не найдено"))
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn upload_checks_owner_question_and_type() {
        let (db, path) = open("upload").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
        let test = create(&config, &db, "Контрольная", &survey(), &key(), false, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let assigned = db
            .assign_test(test.id, &[ivan.id], None, &test.json, &test.answers, now_utc(&config))
            .await
            .unwrap();
        let id = assigned[0].id;

        // Чужой ученик, неизвестный вопрос, запрещённый тип.
        assert!(
            upload(&config, &db, &petr, id, None, "q3_file", "a.pdf", "application/pdf", b"x")
                .await
                .unwrap()
                .is_err()
        );
        assert!(
            upload(&config, &db, &ivan, id, None, "q1", "a.pdf", "application/pdf", b"x")
                .await
                .unwrap()
                .is_err()
        );
        assert_eq!(
            upload(&config, &db, &ivan, id, None, "q3_file", "a.exe", "application/x-msdownload", b"x")
                .await
                .unwrap()
                .err(),
            Some(Refusal::Invalid(storage::BAD_TYPE.into()))
        );
        let saved =
            upload(&config, &db, &ivan, id, None, "q3_file", "ответ.pdf", "application/pdf", b"pdf")
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(saved.filename, "ответ.pdf");
        assert_eq!(saved.size, 3);
        assert!(storage::path(&config.uploads_dir, &saved.path).exists());

        // Ссылка на чужую загрузку в ответах не принимается.
        let other = db
            .assign_test(test.id, &[petr.id], None, &test.json, &test.answers, now_utc(&config))
            .await
            .unwrap();
        let foreign = upload(
            &config,
            &db,
            &petr,
            other[0].id,
            None,
            "q3_file",
            "b.pdf",
            "application/pdf",
            b"pdf",
        )
        .await
        .unwrap()
        .ok()
        .unwrap();
        let stolen = json!({
            "q1": "a", "q2": ["a", "c"], "q3": "x",
            "q3_file": [{"content": format!("/api/uploads/{}", foreign.id), "name": "b.pdf"}]
        });
        assert!(submit(&bot(), &config, &db, &ivan, id, None, stolen, None).await.unwrap().is_err());
        // Своя загрузка принимается.
        let own = json!({
            "q1": "a", "q2": ["a", "c"], "q3": "x",
            "q3_file": [{"content": format!("/api/uploads/{}", saved.id), "name": "ответ.pdf"}]
        });
        submit(&bot(), &config, &db, &ivan, id, None, own, None).await.unwrap().ok().unwrap();
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
    }

    #[tokio::test]
    async fn delete_locked_by_assignments() {
        let (db, path) = open("delete").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let test = create(&config, &db, "Контрольная", &survey(), &key(), false, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        delete(&db, test.id).await.unwrap().ok().unwrap();
        assert!(db.test_by_id(test.id).await.unwrap().is_none());

        let test = create(&config, &db, "Контрольная", &survey(), &key(), false, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        db.assign_test(test.id, &[ivan.id], None, &test.json, &test.answers, now_utc(&config))
            .await
            .unwrap();
        assert_eq!(
            delete(&db, test.id).await.unwrap().err(),
            Some(Refusal::Locked("Тест назначен ученикам"))
        );
        let _ = std::fs::remove_file(&path);
    }
}