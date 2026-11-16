# План: Домашнее задание («ДЗ») — полная цепочка ролей

Задача: к уроку добавить вторую часть помимо «Материалов» — домашнее задание.
Цепочка: **репетитор задаёт ДЗ к уроку → ученик получает задание и прикрепляет
готовую работу → репетитор получает уведомление и смотрит работы.**

Статус: план согласован с пользователем, реализация не начата.

## Согласованные решения

1. **Объём:** бот + веб-приложение (API и Vue-экраны), как сейчас сделаны материалы.
2. **Сроки:** ДЗ доступно для любого **неотменённого** урока, включая прошедшие
   (ДЗ делается после урока). Материалы блокируются `service::locked`
   (прошёл/отменён) — для ДЗ правило другое: блокирует только отмена.
3. **Уведомление репетитору:** когда ученик нажимает «Готово» (конец черновика
   сдачи), одно сообщение. Забытый черновик истекает через 30 минут молча,
   но работы сохранены и видны в счётчиках карточки урока.
4. **Напоминания:** ДЗ с напоминаниями НЕ рассылается (в отличие от материалов).
   Ученик получает задание при назначении и по кнопке «ДЗ».

## Текущее устройство (контекст для реализатора)

- Rust-бот (teloxide 0.13) + Vue 3 mini app (`webapp/`), SQLite (sqlx 0.9, миграции
  в `migrations/` применяются при `Db::connect`).
- Роли: `Role::Tutor` (admin, `config.id`), `Role::Student(Student)` (активный ученик),
  `Role::Stranger` (`src/bot/role.rs`). Права проверяются один раз в
  `match (role, action)` в `src/bot/flow.rs::on_callback`; принадлежность урока
  ученику — через `Db::lesson_recipients` (урок ученика или его группы).
- Материалы — образец для копирования:
  - `src/bot/materials.rs`: экран прикрепления, `on_message` перехватывает сообщения
    репетитора пока жив черновик; `material_of(msg)` достаёт (kind, file_id, text)
    из текста/документа/фото/видео/аудио/голосового.
  - Черновик в таблице `material_drafts` (user_id PK, lesson_id, kind, expires_at),
    `DraftKind::{Materials, Link}`; живёт 30 минут (`DRAFT_MINUTES` в
    `src/service/lessons.rs`), продлевается каждым прикреплённым сообщением.
  - Файлы не скачиваются: хранится `file_id`, пересылка через `notify::send_materials`.
  - `src/service/lessons.rs`: `start_materials`, `send_materials` — проверки и
    `Refusal::{NotFound, Locked, Invalid, Changed}` (HTTP 404/409/422/409).
  - Кнопки: `Action::{AttachMaterials, MaterialsDone, ClearMaterials, ShowMaterials}`
    (`am/mf/mz/mw`), кодирование/разбор в `src/callback.rs` (лимит 64 байта,
    массив `PREFIXES`, тесты round-trip).
  - Карточка урока: `src/bot/lessons.rs::lesson_screen`; ученик: `/my` →
    `my_screen` (кнопка «📎 день время» при наличии материалов).
  - Веб: `src/web/routes/my.rs` (`POST /api/lessons/{id}/materials/send`),
    `src/web/routes/lessons.rs` (`POST .../materials/start`), DTO в `src/web/dto.rs`
    (`LessonDto.materials: i64`), роуты в `src/web/routes/mod.rs`, auth-экстракторы
    `Tutor`, `StudentCaller`, `Caller` в `src/web/auth.rs`.
  - Webapp: `webapp/src/api.ts`, `types.ts` (зеркало DTO), `views/MyView.vue`
    (ученик), `views/LessonView.vue` (репетитор; действий с материалами там ещё
    нет — комментарий «задача 19»). Загрузка файлов в вебе не делается: веб только
    запускает черновик (`startMaterials`), файлы шлются боту в чат.
- Уведомления ученикам — только через `Db::lesson_recipients` + `notify::send_all` /
  `notify::send_with` (недошедшее только логируется). Образец уведомления репетитору
  с кнопкой «Открыть урок» — `service::lessons::cant_come`.
- Конвенции репозитория: `PROGRESS.md` (описание готового + таблица Action),
  `src/RELEASES.md` (новая запись сверху при выкладке функции), тесты рядом с кодом,
  комментарии и тексты интерфейса по-русски.

## Задачи (порядок реализации)

### 1. Миграция `migrations/20261116000000_create_homework.sql`
- Таблица `homework` (задание репетитора), зеркало `materials` без `sent`:
  `id, lesson_id REFERENCES lessons(id), kind TEXT CHECK (kind IN
  ('text','document','photo','video','audio','voice')), file_id TEXT, text TEXT,
  created_at TEXT NOT NULL, CHECK ((kind = 'text') = (file_id IS NULL))`;
  индекс по `lesson_id`.
- Таблица `homework_works` (работы учеников): те же колонки +
  `student_id INTEGER NOT NULL REFERENCES students(id)`; индекс
  `(lesson_id, student_id)`. У группового урока каждый участник сдаёт свою работу.
- Пересобрать `material_drafts` с расширенным CHECK:
  `kind IN ('materials','link','homework','submission')` (SQLite не умеет менять
  CHECK: новая таблица → копия строк → DROP → rename; на `material_drafts` никто
  не ссылается, `defer_foreign_keys` не нужен).

### 2. Модели и БД (`src/models.rs`, `src/db.rs`)
- `DraftKind::Homework`, `DraftKind::Submission` (sqlx lowercase).
- Для чтения задания переиспользовать `Material` (форма совпадает). Для работ —
  новая структура `Work` (поля материала + имя ученика через JOIN students).
- Методы Db (зеркала материалов):
  `add_homework(lesson_id, kind, file_id, text, now) -> count`,
  `homework(lesson_id) -> Vec<Material>`, `homework_count`, `clear_homework`;
  `add_work(lesson_id, student_id, kind, file_id, text, now) -> count` (число работ
  этого ученика к уроку), `works(lesson_id) -> Vec<Work>` (порядок: имя ученика, id),
  `student_works(lesson_id, student_id) -> Vec<Material>`, `work_count(lesson_id)`.
- Методы черновиков (`start_draft/draft/end_draft`) уже обобщены по DraftKind — не менять.

### 3. Сервис — новый `src/service/homework.rs`
- `homework_locked(config, lesson) -> Option<&'static str>`: только «Урок отменён».
- `start_homework(config, db, lesson_id)` — черновик репетитора `DraftKind::Homework`
  (образец `start_materials`, но с новым правилом блокировки).
- `send_homework(bot, db, user_id, student: Option<&Student>, lesson_id)` — образец
  `send_materials`: чужой урок для ученика = NotFound; пусто → NotFound(«Задания нет»).
- `assign_notice(bot, config, db, lesson_id)` — при «Готово» с N>0: ученикам урока
  «К уроку {moment} задано домашнее задание» + кнопка «📝 ДЗ» (`ShowHomework`).
- `start_submission(config, db, student, lesson_id)` — проверка получателя урока и
  неотменённости; черновик `DraftKind::Submission` по `student.user_id`.
- `finish_submission(bot, config, db, student, lesson_id)` — `end_draft`; если работ
  у ученика к уроку >0 → репетитору «{имя} сдал ДЗ к уроку {moment}» (у группового
  добавить название группы, образец `cant_come`) + кнопка «Открыть урок»; ответ
  ученику «Работы отправлены репетитору» / «Вы ничего не прикрепили».
- `send_works(bot, db, user_id, student: Option<&Student>, lesson_id)` — репетитору
  все работы с группировкой по имени ученика (заголовок «Работа: Иван» + материалы),
  ученику только свои; пусто → NotFound(«Работ нет»).
- Зарегистрировать модуль в `src/service/mod.rs`.

### 4. Бот
- Новый `src/bot/homework.rs` (зеркало `materials.rs`):
  - репетитор: `attach_screen` («📝 ДЗ к уроку…», счётчик, кнопки Готово / Показать /
    Очистить), `done` (end_draft + `assign_notice` + карточка урока), `clear`, `show`;
  - ученик: экран задания (задание приходит новыми сообщениями, нажатое сообщение
    становится меню «Сдать работу» / «Мои работы» (если есть) / «К урокам»),
    экран сдачи («Пришлите файлы… Прикреплено: N», кнопка «Готово»), `submit_done`;
  - `material_of` переиспользовать (сделать `pub(super)` в materials.rs).
- `src/bot/materials.rs::on_message`: перехватывать и сообщения **ученика** с живым
  черновиком `Submission` (только личный чат): сохранять работу через `add_work`,
  отвечать «Добавлено… Всего N» + «Готово». Подсказки без черновика не менять.
- `src/bot/lessons.rs`:
  - `lesson_screen`: вне `locked` (но не для отменённых) кнопка «📝 ДЗ», строки
    «📝 Задание: N» и «📥 Работы: M», кнопка «Показать работы» при M>0;
  - `my_screen`: у урока с ДЗ кнопка «📝 {day}» → `ShowHomework`.
- `src/callback.rs`: новые варианты (все влезают в 64 байта):
  | Вариант | Код |
  |---|---|
  | `AttachHomework` | `hw:{id}` |
  | `HomeworkDone` | `hf:{id}` |
  | `ClearHomework` | `hz:{id}` |
  | `ShowHomework` | `ho:{id}` |
  | `BeginSubmission` | `hb:{id}` |
  | `SubmissionDone` | `hd:{id}` |
  | `ShowWorks` | `hr:{id}` (репетитор — все, ученик — свои) |
  Обновить `PREFIXES` (28→35), `Display`/`FromStr`, тесты round-trip с `i64::MIN`.
- `src/bot/flow.rs`: ветки ученика в `match (role, action)` (`ShowHomework`,
  `BeginSubmission`, `SubmissionDone`, `ShowWorks` — редактируют нажатое сообщение,
  как у репетитора); ветки репетитора в `tutor_screen`; `ShowHomework`/`ShowWorks`
  шлют файлы новыми сообщениями (образец `ShowMaterials`).
- `src/bot/commands.rs`: обновить help репетитора и ученика (упомянуть ДЗ).
- Подключить модуль в `src/bot/mod.rs`.

### 5. Веб-API (`src/web/`)
- `dto.rs`: `LessonDto` + `homework: i64`, `works: i64` (репетитору — всего работ,
  ученику — его собственных); `load`/`load_all` получают контекст вызывающего
  (`Option<&Student>`); обновить JSON-пины в тестах.
- Роуты (в `routes/mod.rs`):
  - `POST /lessons/{id}/homework/start` — Tutor, черновик задания;
  - `POST /lessons/{id}/homework/send` — Tutor или ученик урока, задание в чат;
  - `POST /lessons/{id}/homework/clear` — Tutor, удалить задание;
  - `POST /lessons/{id}/homework/submit` — StudentCaller, черновик сдачи;
  - `POST /lessons/{id}/homework/finish` — StudentCaller, конец сдачи + уведомление;
  - `POST /lessons/{id}/homework/works/send` — Tutor все / ученик свои.
- Обработчики в `routes/lessons.rs` (репетитор) и `routes/my.rs` (ученик/общие),
  образец — `materials_start` / `send_materials`.
- Тесты зеркал материалов: роли (401/403), чужой урок (404), отменённый (409),
  прошедший урок — разрешён, неверный id (400), групповой урок — работы по ученикам.

### 6. Веб-приложение (`webapp/src/`)
- `types.ts`: `Lesson` + `homework: number`, `works: number`.
- `api.ts`: `startHomework`, `sendHomework`, `clearHomework`, `submitHomework`,
  `finishHomework`, `sendWorks`.
- `views/MyView.vue` (ученик): «📝 ДЗ» при `homework > 0` (sendHomework);
  «Сдать ДЗ» при `homework > 0` и урок не отменён (submit → заметка «Пришлите файлы
  боту в чат, затем нажмите Готово» + кнопка «Готово» → finishHomework);
  «Мои работы» при `works > 0` (sendWorks).
- `views/LessonView.vue` (репетитор): блок ДЗ для неотменённых уроков (включая
  прошедшие): «📝 Задание: N», «Добавить ДЗ» (startHomework → заметка про чат бота),
  «Показать ДЗ», «Очистить» (через `confirm`), «📥 Работы: M» (sendWorks).
- Файлы по-прежнему шлются боту в чат (`file_id`), загрузку через веб не делать.

### 7. Тесты и документация
- Db: CRUD задания/работ, тест миграции (черновики переживают пересборку, новые
  kind проходят CHECK, FK целы — образец `migration_keeps_lessons_and_links`).
- Сервис: права (чужой урок, отменённый, прошедший разрешён), группа — два ученика
  сдают независимо, уведомление на finish (образец тестов `service/lessons.rs`).
- Callback round-trip, веб-тесты (выше).
- Gates: `cargo test`, `cargo clippy`, `cargo fmt`, сборка/типизация webapp
  (скрипты в `webapp/package.json`).
- `PROGRESS.md`: новый раздел + строки таблицы Action; `src/RELEASES.md`: новая
  запись сверху (заголовок выложенных записей не менять).

## Порядок сборки

миграция/модели/db → сервис → callback → бот → веб-API → webapp → документация.

## Что помнить

- Кнопка — просьба, а не приказ: каждое нажатие перепроверяет роль, существование
  урока и принадлежность (ученику чужой урок выглядит как несуществующий).
- Уведомления ученикам — только через `lesson_recipients` (группа = несколько).
- Сначала отметка/запись в базу, потом отправка; недошедшее сообщение только
  логируется (`notify`).
- Тексты и комментарии по-русски, стиль существующих модулей.