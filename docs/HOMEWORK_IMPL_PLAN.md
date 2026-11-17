# План реализации: Домашнее задание («ДЗ»)

Реализация согласованного плана `docs/HOMEWORK_PLAN.md` (читать его полностью перед
началом любой задачи; решения там не пересматривать). Этот файл — последовательность
самодостаточных задач: каждая секция содержит всё, что нужно реализатору, включая
существующие сигнатуры-образцы, точные тексты и контракты для следующих задач.

## Context

Rust-бот (teloxide 0.13, edition 2024) + Vue 3 mini app (`webapp/`), SQLite (sqlx 0.9,
миграции в `migrations/` применяются в `Db::connect`, `src/db.rs:63`). Функция «ДЗ»
повторяет устройство «Материалов»: репетитор задаёт задание к уроку → ученик получает
его и прикрепляет свою работу → репетитор получает уведомление и смотрит работы.
Образцы для копирования: `src/bot/materials.rs`, `src/service/lessons.rs`
(`start_materials`, `send_materials`, `cant_come`), `src/web/routes/my.rs`
(`send_materials`), `src/web/routes/lessons.rs` (`start_materials`), `src/web/dto.rs`.

Ключевое отличие от материалов: ДЗ доступно для любого **неотменённого** урока,
включая прошедшие (`service::locked` блокирует и прошедшие — для ДЗ нужно новое
правило `homework_locked`). ДЗ с напоминаниями не рассылается. Уведомление репетитору
— одно, при «Готово» ученика; забытый черновик истекает через 30 минут молча
(`DRAFT_MINUTES` в `src/service/lessons.rs:19`), работы сохраняются.

## Approach

Восемь задач в порядке сборки. Порядок согласованного плана (миграция/модели/db →
сервис → callback → бот → веб-API → webapp → документация) скорректирован минимально:
**callback идёт перед сервисом**, потому что `service::homework::assign_notice` шлёт
кнопку `Action::ShowHomework`, которая должна существовать до компиляции сервиса.
Чтобы задача callback компилировалась сама по себе, она добавляет в
`flow.rs::tutor_screen` временные ветки-заглушки (все 7 новых действий → карточка
урока, образец существующей ветки `ShowMaterials`); задача бота заменяет их
настоящими экранами. Каждая задача — один коммит, компилируется и проходит гейты
самостоятельно.

Никаких новых крейтов не нужно (`Cargo.lock` не меняется; CI гоняет `cargo test --locked`).

## Global constraints

Эти правила обязательны для каждой задачи; ревьюер проверяет по ним.

- **Язык:** комментарии и тексты интерфейса — по-русски, стиль существующих модулей.
  Тесты живут рядом с кодом (`#[cfg(test)] mod tests` в том же файле).
- **Гейты (после каждой задачи):**
  1. `cargo test` (сначала точечный прогон, указанный в задаче; CI-гейт — `cargo test --locked`, `.github/workflows/deploy.yml:18`);
  2. `cargo clippy --all-targets -- -D warnings`;
  3. `cargo fmt --check` (если падает — `cargo fmt` и включить правки в свой коммит);
  4. для задач 6–8 дополнительно `pnpm --dir webapp build` (это `vue-tsc --noEmit && vite build`, `webapp/package.json:13`; node_modules уже установлены).
- **Коммиты:** один коммит на задачу. Стиль из `git log`: `<область>: <повелительное наклонение, английский, нижний регистр>`, например `service: swap two individual lessons, exchanging their starts`, `web: swap check and commit endpoints, busy starts in move slots`, `bot: offer, confirm and save a swap of two lessons`. Области: `db`, `bot`, `service`, `web`, `webapp`, `docs`, `releases`, `tests`.
- **Только свои hunks:** `git add <конкретные файлы задачи>` затем `git commit`. Никогда `git add -A` / `git add .`; не коммитить `bot.db`, `.env`, `target/`, чужие правки. Если в рабочем дереве есть чужие изменения — оставить их нетронутыми.
- **Безопасность кнопок:** кнопка — просьба, а не приказ. Каждое нажатие/запрос перепроверяет роль, существование урока и принадлежность; чужой урок для ученика выглядит как несуществующий (`Refusal::NotFound("Урок не найден")`). Права ученика в боте — только ветками в `match (role, action)` в `src/bot/flow.rs::on_callback`.
- **Уведомления ученикам** — только через `Db::lesson_recipients` (`src/db.rs:808`, активные ученики урока или его группы, порядок `s.name, s.id`) + `notify::send_all` / `notify::send_with` / `notify::send_materials` (`src/notify.rs`). Сначала запись в базу, потом отправка; недошедшее только логируется (`notify` уже это делает).
- **Файлы не скачиваются:** хранится `file_id`, пересылка через `notify::send_materials`.

### Сквозные контракты (точные имена; не менять)

**Callback (`src/callback.rs`), 7 новых вариантов `Action` (все с полем `lesson_id: i64`):**

| Вариант | Код | Кто нажимает |
|---|---|---|
| `AttachHomework` | `hw:{id}` | репетитор |
| `HomeworkDone` | `hf:{id}` | репетитор |
| `ClearHomework` | `hz:{id}` | репетитор |
| `ShowHomework` | `ho:{id}` | репетитор и ученик урока |
| `BeginSubmission` | `hb:{id}` | ученик |
| `SubmissionDone` | `hd:{id}` | ученик |
| `ShowWorks` | `hr:{id}` | репетитор (все работы) и ученик (свои) |

`PREFIXES` становится `[&str; 35]` (было 28, `src/callback.rs:411`), добавляются
`"hw", "hf", "hz", "ho", "hb", "hd", "hr"`.

**Модели (`src/models.rs`):** `DraftKind::Homework` → `'homework'`, `DraftKind::Submission`
→ `'submission'` (sqlx `rename_all = "lowercase"`, как существующие `Materials`/`Link`).
Новая структура `Work` и `impl From<&Work> for Material`.

**Db (`src/db.rs`), новые методы (сигнатуры в задаче 2):** `add_homework`, `homework`,
`homework_count`, `clear_homework`, `add_work`, `works`, `student_works`, `work_count`,
`student_work_count`. Методы черновиков `start_draft`/`draft`/`end_draft`
(`src/db.rs:654,677,720`) уже обобщены по `DraftKind` — **не менять**.

**Сервис (`src/service/homework.rs`):** `homework_locked`, `start_homework`,
`send_homework`, `assign_notice`, `start_submission`, `finish_submission`, `send_works`
(сигнатуры и тексты в задаче 4). Переиспользуются `service::lessons::{Reply, draft_expires}`,
`service::{Refusal, now_utc}`, `service::locked` — **только для материалов, не для ДЗ**.

**Веб-API:** `LessonDto` + поля `homework: i64`, `works: i64`; `LessonDto::load`/`load_all`
получают `student: Option<&Student>` (репетитор → `None` → всего работ; ученик →
`Some` → его собственных). Роуты (все `POST`, под `/api`):
`/lessons/{id}/homework/start` (Tutor, 204), `/lessons/{id}/homework/send` (Caller,
`{"message": ...}`), `/lessons/{id}/homework/clear` (Tutor, 204),
`/lessons/{id}/homework/submit` (StudentCaller, 204), `/lessons/{id}/homework/finish`
(StudentCaller, `{"message": ...}`), `/lessons/{id}/homework/works/send` (Caller,
`{"message": ...}`).

**Webapp:** `Lesson` + `homework: number`, `works: number`; методы `api.startHomework`,
`api.sendHomework`, `api.clearHomework`, `api.submitHomework`, `api.finishHomework`,
`api.sendWorks`.

**Отказы сервиса → HTTP** (`src/web/error.rs:25`): `NotFound` → 404, `Locked`/`Changed`
→ 409, `Invalid` → 422. Роли: `Tutor` (`src/web/auth.rs:127`, 403 `TUTOR_ONLY`),
`StudentCaller` (`auth.rs:147`, 403 `STUDENT_ONLY` для репетитора, `STRANGER` для
постороннего), `Caller` (`auth.rs:104`, репетитор или активный ученик; посторонний —
403 `STRANGER`). Неверный id в пути → 400 `{"error": "Неверный запрос"}` (`ApiPath`,
`src/web/extract.rs:15`). Нет подписи → 401 `NO_AUTH`.

---

### Task 1: Миграция `homework`, `homework_works` и пересборка `material_drafts`

**Goal:** новая миграция создаёт таблицы задания и работ и расширяет CHECK черновиков
до четырёх видов; существующие черновики переживают пересборку. Тест миграции проходит.
Non-goals: модели, методы Db, сервис (задача 2+); менять существующие миграции нельзя.

**Files:**
- `migrations/20261116000000_create_homework.sql` — создать (имя точно такое).
- `src/db.rs` — только добавить тест в существующий `#[cfg(test)] mod tests`.

**Образцы:** `migrations/20261024000000_create_materials.sql` (форма `materials` и
`material_drafts`), `migrations/20261030000000_add_stream_url.sql` (колонка `kind`
с CHECK `('materials', 'link')`), тест `migration_keeps_lessons_and_links`
(`src/db.rs:1080`: `sqlx::migrate!("./migrations").run_to(<версия>, &pool)`, затем
`Db::connect`, затем `PRAGMA foreign_key_check`).

**Steps:**
1. Создать миграцию с содержимым (комментарии по-русски, стиль существующих файлов):
   ```sql
   -- Домашнее задание к уроку: зеркало materials без sent (с напоминаниями не шлётся).
   CREATE TABLE homework (
       id         INTEGER PRIMARY KEY NOT NULL,
       lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
       kind       TEXT NOT NULL
                  CHECK (kind IN ('text', 'document', 'photo', 'video', 'audio', 'voice')),
       -- NULL для kind = 'text'.
       file_id    TEXT,
       -- Текст сообщения или подпись к файлу.
       text       TEXT,
       created_at TEXT NOT NULL,
       CHECK ((kind = 'text') = (file_id IS NULL))
   );

   CREATE INDEX homework_lesson ON homework (lesson_id);

   -- Работы учеников: у группового урока каждый участник сдаёт свою.
   CREATE TABLE homework_works (
       id         INTEGER PRIMARY KEY NOT NULL,
       lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
       student_id INTEGER NOT NULL REFERENCES students (id),
       kind       TEXT NOT NULL
                  CHECK (kind IN ('text', 'document', 'photo', 'video', 'audio', 'voice')),
       file_id    TEXT,
       text       TEXT,
       created_at TEXT NOT NULL,
       CHECK ((kind = 'text') = (file_id IS NULL))
   );

   CREATE INDEX homework_works_lesson_student ON homework_works (lesson_id, student_id);

   -- SQLite не умеет менять CHECK: новая таблица, копия строк, DROP, rename.
   -- На material_drafts никто не ссылается, defer_foreign_keys не нужен.
   CREATE TABLE material_drafts_new (
       user_id    INTEGER PRIMARY KEY NOT NULL,
       lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
       kind       TEXT NOT NULL DEFAULT 'materials'
                  CHECK (kind IN ('materials', 'link', 'homework', 'submission')),
       expires_at TEXT NOT NULL
   );

   INSERT INTO material_drafts_new (user_id, lesson_id, kind, expires_at)
   SELECT user_id, lesson_id, kind, expires_at FROM material_drafts;

   DROP TABLE material_drafts;

   ALTER TABLE material_drafts_new RENAME TO material_drafts;
   ```
   Важно: `ALTER TABLE ... RENAME` здесь безопасен, потому что на пересобираемую
   таблицу никто не ссылается (запрет из `20261028000000_create_groups.sql` касается
   только `lessons`, на который ссылаются дети). `PRAGMA defer_foreign_keys` не нужен.
2. В `src/db.rs` tests добавить `#[tokio::test] async fn migration_keeps_drafts_and_widens_kind()`
   по образцу `migration_keeps_lessons_and_links` (`src/db.rs:1080`):
   - временный файл `bot-test-migration-homework-{pid}.db`, пул через
     `SqlitePoolOptions` + `SqliteConnectOptions::from_str(...).create_if_missing(true)`;
   - `sqlx::migrate!("./migrations").run_to(20261030000000, &pool)` — схема до новой миграции;
   - вставить `users (1, NULL, 'Иван')`, `students (3, 1, 'Иван')`, урок id 7
     (образец вставки уроков в том же тесте, `at(10, 11)`), два черновика:
     `INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at) VALUES (1, 7, 'materials', ?)`
     и `(2, 7, 'link', ?)` (срок — `at(20, 21).end`);
   - `pool.close().await`, затем `Db::connect(&url)`;
   - проверки: `db.draft(1, at(10, 11).start)` == `Some((7, DraftKind::Materials))`,
     `db.draft(2, ...)` == `Some((7, DraftKind::Link))` (строки пережили пересборку);
   - сырые `INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)` с
     `'homework'` (user 3) и `'submission'` (user 4) проходят; вид `'bogus'` — ошибка;
   - `PRAGMA foreign_key_check` пуст;
   - вставки-сироты запрещены: `INSERT INTO homework (lesson_id, kind, text, created_at) VALUES (999, 'text', 'x', ?)` — ошибка; то же для `homework_works` с несуществующими `lesson_id`/`student_id`;
   - индексы на месте: `SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'homework_lesson'` == 1, то же для `homework_works_lesson_student`;
   - в конце `drop(db); let _ = std::fs::remove_file(&path);`.
   Использовать только существующие варианты `DraftKind` (`Materials`, `Link`) —
   новых ещё нет (задача 2).

**Tests and gates:**
- `cargo test db::tests::migration_keeps_drafts_and_widens_kind`
- `cargo test` (все существующие тесты, включая `migration_keeps_lessons_and_links`, должны пройти: новая миграция применяется и к старым сценариям)
- `cargo clippy --all-targets -- -D warnings`
- `cargo fmt --check`

**Коммит:** `db: homework tables and wider draft kinds` (файлы: новая миграция, `src/db.rs`).

---

### Task 2: Модели и методы Db для задания и работ

**Goal:** `DraftKind::Homework`/`Submission`, структура `Work`, CRUD-методы Db; тесты
CRUD и CHECK проходят. Non-goals: сервис, бот, веб; методы черновиков не менять.

**Files:**
- `src/models.rs` — расширить `DraftKind` (строки 127–132), добавить `Work` и конверсию.
- `src/db.rs` — добавить методы в `impl Db` рядом с материалами (после `material_count`, строка 650) и тест.

**Интерфейсы (производит для задач 4–6):**

В `src/models.rs`:
```rust
/// Чем станет следующее сообщение: материал, ссылка, задание ДЗ или работа ученика.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(rename_all = "lowercase")]
pub enum DraftKind {
    Materials,
    Link,
    Homework,
    Submission,
}

/// Работа ученика к уроку: материал плюс имя ученика (JOIN students).
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct Work {
    pub id: i64,
    pub kind: MaterialKind,
    pub file_id: Option<String>,
    pub text: Option<String>,
    pub student_name: String,
}

impl From<&Work> for Material {
    fn from(work: &Work) -> Material {
        Material {
            id: work.id,
            kind: work.kind,
            file_id: work.file_id.clone(),
            text: work.text.clone(),
        }
    }
}
```
(существующий `Material`: `src/models.rs:117`, поля `id, kind, file_id, text`;
комментарий к `DraftKind` обновить по смыслу).

В `src/db.rs` (зеркала материалов; образцы сигнатур — `add_material` `src/db.rs:579`,
`materials` `:602`, `clear_materials` `:636`, `material_count` `:644`):
```rust
/// Прикрепляет задание к уроку. Возвращает, сколько заданий у урока теперь.
pub async fn add_homework(&self, lesson_id: i64, kind: MaterialKind, file_id: Option<&str>, text: Option<&str>, now: DateTime<Utc>) -> Result<i64>
/// Все задания урока в порядке добавления (SELECT id, kind, file_id, text ... ORDER BY id).
pub async fn homework(&self, lesson_id: i64) -> Result<Vec<Material>>
pub async fn homework_count(&self, lesson_id: i64) -> Result<i64>
/// Удаляет все задания урока. Возвращает, сколько удалено.
pub async fn clear_homework(&self, lesson_id: i64) -> Result<u64>
/// Прикрепляет работу ученика. Возвращает, сколько работ этого ученика у урока теперь.
pub async fn add_work(&self, lesson_id: i64, student_id: i64, kind: MaterialKind, file_id: Option<&str>, text: Option<&str>, now: DateTime<Utc>) -> Result<i64>
/// Все работы урока с именем ученика: ORDER BY s.name, w.id.
pub async fn works(&self, lesson_id: i64) -> Result<Vec<Work>>
/// Работы одного ученика к уроку в порядке добавления (ORDER BY id).
pub async fn student_works(&self, lesson_id: i64, student_id: i64) -> Result<Vec<Material>>
/// Всего работ у урока (все ученики).
pub async fn work_count(&self, lesson_id: i64) -> Result<i64>
/// Работ одного ученика у урока.
pub async fn student_work_count(&self, lesson_id: i64, student_id: i64) -> Result<i64>
```
SQL: `add_homework`/`add_work` — `INSERT INTO homework (lesson_id, kind, file_id, text, created_at) VALUES (?, ?, ?, ?, ?)` / `INSERT INTO homework_works (lesson_id, student_id, kind, file_id, text, created_at) VALUES (?, ?, ?, ?, ?, ?)`, затем вернуть соответствующий count (как `add_material` возвращает `material_count`). `works`:
```sql
SELECT w.id, w.kind, w.file_id, w.text, s.name AS student_name
FROM homework_works w JOIN students s ON s.id = w.student_id
WHERE w.lesson_id = ? ORDER BY s.name, w.id
```
`student_works`: `SELECT id, kind, file_id, text FROM homework_works WHERE lesson_id = ? AND student_id = ? ORDER BY id`. Count-методы — `SELECT COUNT(*)` через `query_scalar`, как `material_count`. `student_work_count` нужен для счётчика ученика в DTO и на экране сдачи (в согласованном списке его нет — это минимальное необходимое дополнение).

**Steps:**
1. `src/models.rs`: добавить варианты `DraftKind`, `Work`, `From<&Work> for Material` (выше).
2. `src/db.rs`: импортировать `Work` в `use crate::models::{...}` (строка 2); добавить 9 методов.
3. Тест `#[tokio::test] async fn homework_and_works_crud()` в tests `src/db.rs` по образцу `materials_are_sent_once_and_drafts_expire` (`src/db.rs:1942`; хелперы `user(...)`, `at(start, end)`, `Booking::Added`, `db.add_lessons`):
   - два ученика («Иван», «Пётр»), урок через `db.add_lessons(Who::Student(ivan.id), &[at(10, 11)])`;
   - `add_homework` текст → count 1, документ с `file_id` → count 2; `homework` отдаёт оба в порядке id; `add_homework(Photo, None, None)` — ошибка CHECK; `add_homework(Text, Some("F"), ...)` — ошибка CHECK;
   - `add_work` Ивана → 1, ещё одна → 2; `add_work` Петра → 1; `work_count` == 3; `student_work_count(ivan)` == 2; `student_works(ivan)` len 2; `works` порядок: сначала все работы Ивана, потом Петра (имя, id); `student_name` корректен;
   - черновики: `start_draft(1, id, DraftKind::Homework, now+30min)` → `draft` == `Some((id, DraftKind::Homework))`; `start_draft(2, id, DraftKind::Submission, ...)` → `Some((id, DraftKind::Submission))`; `end_draft` стирает;
   - `clear_homework` == 2, `homework_count` == 0; работы не затронуты;
   - сирота: `add_work` с несуществующим `student_id` — ошибка FK;
   - `drop(db); remove_file`.

**Tests and gates:**
- `cargo test db::tests::homework_and_works_crud`
- `cargo test`
- `cargo clippy --all-targets -- -D warnings`
- `cargo fmt --check`

**Коммит:** `db: homework and works CRUD` (файлы: `src/models.rs`, `src/db.rs`).

---

### Task 3: Callback-коды ДЗ и сдачи

**Goal:** 7 новых вариантов `Action` кодируются/разбираются, влезают в 64 байта;
`PREFIXES` = 35; round-trip тесты проходят; крейт компилируется (временные ветки в
`tutor_screen`). Non-goals: настоящие экраны (задача 5), сервис.

**Files:**
- `src/callback.rs` — варианты, `Display`, `FromStr`, `PREFIXES`, тесты.
- `src/bot/flow.rs` — только временные ветки в `tutor_screen` (задача 5 их заменит).

**Образцы (существующий код):** варианты материалов `src/callback.rs:111–118`;
`Display`: `Action::AttachMaterials { lesson_id } => write!(f, "am:{lesson_id}")`
(`:275`); `FromStr`: `["am", id] => Action::AttachMaterials { lesson_id: number(id)? }`
(`:375`); `PREFIXES` (`:411`):
```rust
const PREFIXES: [&str; 28] = [
    "ad", "st", "dy", "tm", "rp", "ok", "ls", "ca", "cl", "mo", "md", "mt", "mc", "mv", "sc", "sw",
    "un", "wk", "nc", "am", "mf", "mz", "mw", "sl", "sx", "gm", "tg", "x",
];
```
Round-trip тест `every_action_round_trips_within_limit` (`:638`) гоняет `all_actions()`
(`:475`), включая `Action::ShowMaterials { lesson_id: i64::MIN }`.

**Steps:**
1. В `enum Action` после `ShowMaterials` (строка 118) добавить 7 вариантов с русскими
   doc-комментариями (контрактная таблица в Global constraints):
   ```rust
   /// ДЗ: следующие сообщения репетитора становятся заданием к уроку.
   AttachHomework { lesson_id: i64 },
   /// ДЗ: закончить черновик задания, разослать ученикам, вернуться к карточке урока.
   HomeworkDone { lesson_id: i64 },
   /// ДЗ: удалить задание урока.
   ClearHomework { lesson_id: i64 },
   /// ДЗ: прислать задание нажавшему (репетитору или ученику урока).
   ShowHomework { lesson_id: i64 },
   /// Сдача: следующие сообщения ученика становятся его работой к уроку.
   BeginSubmission { lesson_id: i64 },
   /// Сдача: закончить черновик, уведомить репетитора.
   SubmissionDone { lesson_id: i64 },
   /// Работы: прислать нажавшему (репетитору все, ученику его).
   ShowWorks { lesson_id: i64 },
   ```
2. `Display`: 7 веток по образцу `am` — `write!(f, "hw:{lesson_id}")`, `hf`, `hz`, `ho`,
   `hb`, `hd`, `hr`.
3. `FromStr`: 7 веток `["hw", id] => Action::AttachHomework { lesson_id: number(id)? }` и т.д.
4. `PREFIXES`: `[&str; 35]`, добавить `"hw", "hf", "hz", "ho", "hb", "hd", "hr"`
   (порядок: после `"mw"`, перед `"sl"`).
5. Тесты: в `all_actions()` добавить все 7 вариантов с `lesson_id: 7` и по одному с
   `i64::MIN` (например `ShowHomework { lesson_id: i64::MIN }`, `ShowWorks { lesson_id: i64::MIN }`);
   в `encoding_is_compact` добавить пины `Action::AttachHomework { lesson_id: 7 }.to_string() == "hw:7"`
   и `"ho:7".parse::<Action>() == Ok(Action::ShowHomework { lesson_id: 7 })`;
   в `wrong_field_count_is_rejected` добавить `"hw"`, `"hd:1:2"` → `WrongFieldCount`;
   в `letters_instead_of_numbers_are_rejected` — `"hr:abc"` → `BadNumber`.
6. `src/bot/flow.rs::tutor_screen` (match по `Action`, строка 132): добавить 7 временных
   веток рядом с веткой `ShowMaterials` (строка 197), все → карточка урока:
   ```rust
   // Временно: настоящие экраны ДЗ подключит задача 5.
   Action::AttachHomework { lesson_id }
   | Action::HomeworkDone { lesson_id }
   | Action::ClearHomework { lesson_id }
   | Action::ShowHomework { lesson_id }
   | Action::BeginSubmission { lesson_id }
   | Action::SubmissionDone { lesson_id }
   | Action::ShowWorks { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
   ```
   Без этого match по `Action` не полный и крейт не скомпилируется. В `on_callback` новые действия
   ученика пока попадают в общую ветку `(Role::Student(_) | Role::Stranger, action)`
   («Эта кнопка не для вас») — это временно, задача 5 добавит настоящие ветки.

**Tests and gates:**
- `cargo test callback`
- `cargo test`
- `cargo clippy --all-targets -- -D warnings`
- `cargo fmt --check`

**Коммит:** `bot: callback codes for homework and submissions` (файлы: `src/callback.rs`, `src/bot/flow.rs`).

---

### Task 4: Сервис `src/service/homework.rs`

**Goal:** проверки и уведомления ДЗ/сдачи как отдельный модуль; тесты прав, группы и
уведомления проходят. Non-goals: экраны бота, веб-роуты.

**Files:**
- `src/service/homework.rs` — создать.
- `src/service/mod.rs` — зарегистрировать `pub mod homework;` (по алфавиту: после `booking`, строка 4).

**Переиспользовать (не дублировать):**
- `service::lessons::Reply` (`src/service/lessons.rs:22`): `pub struct Reply { pub message: &'static str, pub delivered: bool }`;
- `service::lessons::draft_expires(config) -> DateTime<Utc>` (`:55`, +30 минут);
- `service::{Refusal, now_utc}` (`src/service/mod.rs:19,41`); `Refusal::{NotFound, Locked}` с `&'static str`;
- `service::lessons::cant_come` (`:103`) — образец проверки получателя и уведомления репетитору с кнопкой;
- `service::lessons::send_materials` (`:154`) — образец `send_homework`/`send_works`;
- `service::lessons::start_materials` (`:193`) — образец `start_homework`/`start_submission`;
- `notify::{send, send_with, send_materials}` (`src/notify.rs`), `text::moment` («вторник, 3.11 в 17:00», `src/text.rs:90`), `Db::lesson_recipients` (`src/db.rs:808`);
- методы Db из задачи 2.

**Интерфейсы (точные сигнатуры и тексты; потребляют задачи 5 и 6):**
```rust
/// Почему урок нельзя задавать/сдавать ДЗ; None — можно. В отличие от locked,
/// прошедший урок разрешён: ДЗ делается после урока. Блокирует только отмена.
pub fn homework_locked(config: &Config, lesson: &LessonDetails) -> Option<&'static str>
// Cancelled → Some("Урок отменён"), иначе None.

/// Черновик задания репетитора (DraftKind::Homework по config.id).
pub async fn start_homework(config: &Config, db: &Db, lesson_id: i64) -> Result<Result<LessonDetails, Refusal>>
// db.lesson → None: NotFound("Урок не найден"); homework_locked → Locked(reason);
// db.start_draft(config.id, lesson_id, DraftKind::Homework, draft_expires(config)); Ok(lesson).

/// Присылает задание репетитору или ученику урока (student).
pub async fn send_homework(bot: &Bot, db: &Db, user_id: i64, student: Option<&Student>, lesson_id: i64) -> Result<Result<Reply, Refusal>>
// Точь-в-точь send_materials: урока нет → NotFound("Урок не найден");
// student Some и не в lesson_recipients → NotFound("Урок не найден");
// db.homework пуст → NotFound("Задания нет");
// notify::send_materials(bot, user_id, &homework):
//   true → Reply { message: "Задание отправлено", delivered: true }
//   false → Reply { message: "Не всё задание удалось отправить", delivered: false }

/// При «Готово» репетитора с N>0: каждому получателю урока одно сообщение
/// «К уроку {moment} задано домашнее задание» + кнопка «📝 ДЗ» (ShowHomework).
/// Возвращает, дошло ли всем (пустой список — true). Урока нет — Ok(false).
pub async fn assign_notice(bot: &Bot, config: &Config, db: &Db, lesson_id: i64) -> Result<bool>
// let Some(lesson) = db.lesson(lesson_id).await? else { return Ok(false) };
// let moment = text::moment(config.local(lesson.starts_at));
// let text = format!("К уроку {moment} задано домашнее задание");
// keyboard: InlineKeyboardMarkup::new([vec![InlineKeyboardButton::callback("📝 ДЗ", Action::ShowHomework { lesson_id }.to_string())]])
// (как cant_come, src/service/lessons.rs:134);
// for user_id in db.lesson_recipients(lesson_id).await? { delivered &= notify::send_with(bot, user_id, &text, keyboard.clone()).await; }

/// Черновик сдачи ученика (DraftKind::Submission по student.user_id).
pub async fn start_submission(config: &Config, db: &Db, student: &Student, lesson_id: i64) -> Result<Result<LessonDetails, Refusal>>
// Проверки как cant_come: сначала lesson_recipients содержит student.user_id,
// иначе NotFound("Урок не найден"); затем db.lesson → NotFound("Урок не найден");
// затем homework_locked → Locked(reason);
// db.start_draft(student.user_id, lesson_id, DraftKind::Submission, draft_expires(config)); Ok(lesson).

/// Конец сдачи: end_draft; если работ у ученика к уроку > 0 — уведомление репетитору.
pub async fn finish_submission(bot: &Bot, config: &Config, db: &Db, student: &Student, lesson_id: i64) -> Result<Result<Reply, Refusal>>
// Те же проверки, что start_submission (получатель, существование, homework_locked).
// db.end_draft(student.user_id).await?;
// let count = db.student_work_count(lesson_id, student.id).await?;
// count == 0 → Reply { message: "Вы ничего не прикрепили", delivered: true };
// count > 0:
//   let moment = text::moment(config.local(lesson.starts_at));
//   текст репетитору (образец cant_come, :125):
//     групповой (lesson.group_id.is_some()): format!("{} ({}) сдал ДЗ к уроку {moment}", student.name, lesson.title)
//     иначе: format!("{} сдал ДЗ к уроку {moment}", student.name)
//   кнопка «Открыть урок» → Action::OpenLesson { lesson_id } (как cant_come, :134);
//   let delivered = notify::send_with(bot, config.id, text, keyboard).await;
//   Reply { message: "Работы отправлены репетитору", delivered }

/// Присылает работы: репетитору все с группировкой по ученику, ученику только свои.
pub async fn send_works(bot: &Bot, db: &Db, user_id: i64, student: Option<&Student>, lesson_id: i64) -> Result<Result<Reply, Refusal>>
// Урока нет / чужой урок ученику → NotFound("Урок не найден") (как send_materials).
// student Some: works = db.student_works(lesson_id, student.id) → Vec<Material>, без заголовков;
// student None: works = db.works(lesson_id) → Vec<Work>;
// пусто → NotFound("Работ нет");
// репетитор: for chunk in works.chunk_by(|a, b| a.student_name == b.student_name) {
//   delivered &= notify::send(bot, user_id, format!("Работа: {}", chunk[0].student_name)).await;
//   let materials: Vec<Material> = chunk.iter().map(Material::from).collect();
//   delivered &= notify::send_materials(bot, user_id, &materials).await;
// }
// ученик: notify::send_materials(bot, user_id, &works);
// true → Reply { message: "Работы отправлены", delivered: true }
// false → Reply { message: "Не все работы удалось отправить", delivered: false }
```
Заголовок модуля (русский, образец `src/service/lessons.rs:1`): «Домашнее задание и
сдача работ: проверки, запись в базу и уведомления. Экранов здесь нет.»
Импорты: `use super::{Refusal, now_utc}; use super::lessons::{Reply, draft_expires};`
`use crate::callback::Action; use crate::config::Config; use crate::db::Db;`
`use crate::models::{DraftKind, LessonDetails, LessonStatus, Material, Student};`
`use crate::{notify, text}; use anyhow::Result; use teloxide::{prelude::*, types::{InlineKeyboardButton, InlineKeyboardMarkup}};`

**Steps:**
1. Создать модуль с функциями выше; зарегистрировать в `src/service/mod.rs`.
2. Тесты в том же файле, обвязку скопировать из `src/service/lessons.rs` tests
   (`open(name)`, `config()`, `bot()` — недостижимый Bot API `http://127.0.0.1:9/`,
   `tomorrow(h)`, `student(db, id, name)`, `lesson_of(db, student, start)` через
   `booking::commit`; строки 221–292):
   - `homework_start_and_send`: несуществующий/чужой урок → `NotFound("Урок не найден")`;
     пусто → `NotFound("Задания нет")`; `start_homework` → `db.draft(config.id, now_utc)` ==
     `Some((id, DraftKind::Homework))`; **прошедший урок разрешён**: создать урок
     `db.add_lessons(Who::Student(ivan.id), &[прошедший интервал])` (например
     `config.now().with_timezone(&Utc) - TimeDelta::days(1)`, конец +1 час) —
     `start_homework` Ok; отменённый (`cancel`) → `Locked("Урок отменён")`;
     после `add_homework` `send_homework` → `Reply { message: "Не всё задание удалось отправить", delivered: false }`.
   - `submission_checks`: чужой урок → NotFound; отменённый → Locked("Урок отменён");
     свой → черновик `Some((id, DraftKind::Submission))` по `student.user_id`;
     `finish_submission` без работ → `Reply { message: "Вы ничего не прикрепили", delivered: true }`
     и черновик стёрт; после `add_work` → `Reply { message: "Работы отправлены репетитору", delivered: false }`.
   - `group_students_submit_independently`: группа из двух учеников (`db.upsert_group`,
     `toggle_member`, `booking::commit(Who::Group(...))`); каждый `start_submission` +
     `add_work` + `finish_submission`; `work_count` == 2, `student_work_count` каждого == 1;
     `works` упорядочен по имени; `send_works` ученику отдаёт только его (проверить через
     `student_works`), чужому ученику не из группы → NotFound.
   - `send_works_empty_and_foreign`: пусто → `NotFound("Работ нет")`; чужой урок ученику →
     `NotFound("Урок не найден")`; репетитору после работ → `Reply { message: "Не все работы удалось отправить", delivered: false }`.
   - `assign_notice_delivery`: урок с учеником → `false` (бот недостижим); групповой урок
     без участников → `true`; несуществующий урок → `false`.

**Tests and gates:**
- `cargo test service::homework`
- `cargo test`
- `cargo clippy --all-targets -- -D warnings`
- `cargo fmt --check`

**Коммит:** `service: homework assignment and submission rules` (файлы: `src/service/homework.rs`, `src/service/mod.rs`).

---

### Task 5: Бот — экраны ДЗ и сдачи

**Goal:** репетитор задаёт/чистит/показывает ДЗ, ученик получает задание, сдаёт работу
и смотрит свои; карточка урока и `/my` показывают счётчики и кнопки; help упоминает ДЗ.
Non-goals: веб-API, webapp.

**Files:**
- `src/bot/homework.rs` — создать (зеркало `src/bot/materials.rs`).
- `src/bot/mod.rs` — добавить `pub mod homework;` (по алфавиту, после `groups`).
- `src/bot/materials.rs` — `material_of` → `pub(super)`; `attach()` ветвится по `DraftKind`; `on_message` перехватывает черновик `Submission` ученика.
- `src/bot/lessons.rs` — `lesson_screen` (строка 137) и `my_screen` (строка 284).
- `src/bot/flow.rs` — ветки ученика в `on_callback`, ветки репетитора в `tutor_screen` (заменить заглушки задачи 3), `ShowHomework`/`ShowWorks` репетитора в `on_callback`.
- `src/bot/commands.rs` — doc-комментарий `Command::My` (строка 33).

**Переиспользовать:** `super::flow::Screen` (`Screen::new(text, keyboard)`),
`super::keyboards::{button, none}`, `super::lessons::{back_to_lesson, lesson_gone, lesson_screen, to_week}`,
`super::role::Role`, `super::materials::material_of` (после изменения видимости),
`service::homework::*` (задача 4), `service::lessons::draft_expires`, `service::now_utc`,
`text::{moment, count}`, `Db`-методы задачи 2. Образец экрана — `materials::attach_screen`
(`src/bot/materials.rs:25`), образец перехвата — `materials::attach` (`:144`) и
`on_message` (`:95`).

**Интерфейсы нового модуля `src/bot/homework.rs` (потребляет flow.rs):**
```rust
/// Экран прикрепления задания репетитором (зеркало materials::attach_screen).
pub async fn attach_screen(config: &Config, db: &Db, lesson_id: i64, notice: Option<&str>) -> Result<Screen>
/// «Готово» репетитора: end_draft + assign_notice (если заданий > 0) + карточка урока.
pub async fn done(bot: &Bot, config: &Config, db: &Db, lesson_id: i64) -> Result<Screen>
/// Удаляет задание неотменённого урока (прошедший — можно), снова экран прикрепления.
pub async fn clear(config: &Config, db: &Db, lesson_id: i64) -> Result<Screen>
/// Присылает задание нажавшему, возвращает подсказку (зеркало materials::show).
pub async fn show(bot: &Bot, db: &Db, user_id: i64, student: Option<&Student>, lesson_id: i64) -> Result<String>
/// Присылает работы нажавшему, возвращает подсказку.
pub async fn show_works(bot: &Bot, db: &Db, user_id: i64, student: Option<&Student>, lesson_id: i64) -> Result<String>
/// Меню ученика после просмотра задания: «Сдать работу» / «Мои работы».
pub async fn student_menu(config: &Config, db: &Db, student: &Student, lesson_id: i64) -> Result<Screen>
/// Экран сдачи: черновик Submission, счётчик работ ученика, кнопка «Готово».
pub async fn submit_screen(config: &Config, db: &Db, student: &Student, lesson_id: i64) -> Result<Screen>
/// «Готово» ученика: finish_submission, ответ ученику.
pub async fn submit_done(bot: &Bot, config: &Config, db: &Db, student: &Student, lesson_id: i64) -> Result<Screen>
/// Сообщение репетитора с живым черновиком Homework (вызывается из materials::attach).
pub(super) async fn attach(config: &Config, db: &Db, lesson_id: i64, msg: &Message) -> Result<Option<Screen>>
/// Сообщение ученика с живым черновиком Submission (вызывается из materials::on_message).
pub(super) async fn attach_submission(config: &Config, db: &Db, student: &Student, msg: &Message) -> Result<Option<Screen>>
```

**Точные тексты и поведение:**
- `attach_screen`: `start_homework`; `NotFound` → `lesson_gone()`; иной отказ →
  `back_to_lesson(&refusal.text(), lesson_id)`. Строки: `notice` (если есть);
  `format!("📝 ДЗ к уроку: {}, {}", lesson.title, text::moment(config.local(lesson.starts_at)))`;
  `"Пришлите текст или файлы: документы, фото, видео, аудио, голосовые. Ученик получит задание сразу, ещё оно доступно по кнопке «📝 ДЗ»."`;
  `format!("Прикреплено: {count}")` (`db.homework_count`). Клавиатура `keyboard(lesson_id, count)`:
  ряд «Готово» (`HomeworkDone`); при `count > 0` ряд «Показать» (`ShowHomework`) +
  «Очистить» (`ClearHomework`) — зеркало `materials::keyboard` (`src/bot/materials.rs:212`).
- `done`: `db.end_draft(config.id)`; если `db.homework_count(lesson_id) > 0` —
  `assign_notice(bot, config, db, lesson_id)` (результат доставки не показываем,
  недошедшее уже залогировано); затем `lesson_screen(config, db, lesson_id)`.
- `clear`: зеркало `materials::clear` (`:63`), но `homework_locked` вместо `locked`:
  урока нет → `lesson_gone()`; отменён → `back_to_lesson(reason, lesson_id)`;
  `removed = db.clear_homework`; `notice = text::count(removed as usize, ["задание", "задания", "заданий"])`;
  `attach_screen(config, db, lesson_id, Some(&format!("Удалено: {notice}")))`.
- `show`/`show_works`: зеркало `materials::show` (`:77`) — `Ok(reply) => reply.message.to_string()`,
  `Err(refusal) => refusal.text()`, вызов `send_homework`/`send_works`.
- `attach` (репетитор): `db.lesson` нет → `end_draft(config.id)` + `lesson_gone()`;
  `homework_locked` → `end_draft` + `back_to_lesson(&format!("{reason}, задание не сохранено"), lesson_id)`;
  `material_of(msg)` None → `Screen::new("Такое сообщение прикрепить нельзя. Подойдут текст, документ, фото, видео, аудио или голосовое", keyboard(lesson_id, db.homework_count(lesson_id).await?))`;
  иначе `count = db.add_homework(...)`, продлить черновик
  `db.start_draft(config.id, lesson_id, DraftKind::Homework, draft_expires(config))`,
  `Screen::new(format!("📝 Добавлено к уроку {}, {}. Всего: {count}", lesson.title, text::moment(config.local(lesson.starts_at))), keyboard(lesson_id, count))`.
- `student_menu`: урока нет → `lesson_gone()`; `db.homework_count == 0` →
  `Screen::new("Задания нет", none())`; иначе строки
  `format!("📝 ДЗ к уроку: {}, {}", lesson.title, moment)` и `"Ваши уроки: /my"`;
  кнопки: «Сдать работу» (`BeginSubmission`) если `lesson.status != LessonStatus::Cancelled`;
  «Мои работы» (`ShowWorks`) если `db.student_work_count(lesson_id, student.id) > 0`.
  («К урокам» из согласованного плана — строка-подсказка `/my`, не кнопка: действия
  для `/my` в `Action` нет, таблица кодов фиксирована; см. Open questions.)
- `submit_screen`: `start_submission`; отказ → `Screen::new(refusal.text(), none())`
  (ученику `back_to_lesson` не подходит: `OpenLesson` — кнопка репетитора). Строки:
  `format!("📝 Сдача ДЗ к уроку: {}, {}", lesson.title, moment)`;
  `"Пришлите файлы или текст работы: документы, фото, видео, аудио, голосовые. Когда закончите, нажмите «Готово»."`;
  `format!("Прикреплено: {count}")` (`db.student_work_count`). Клавиатура: один ряд
  «Готово» (`SubmissionDone`).
- `attach_submission`: `db.draft(student.user_id, now_utc(config))` None → `Ok(None)`;
  вид не `Submission` → `Ok(None)`; урока нет → `end_draft` + `lesson_gone()`;
  `homework_locked` → `end_draft` + `Screen::new(format!("{reason}, работа не сохранена"), none())`;
  `material_of` None → `Screen::new("Такое сообщение прикрепить нельзя. Подойдут текст, документ, фото, видео, аудио или голосовое", submit_keyboard(lesson_id))`;
  иначе `count = db.add_work(lesson_id, student.id, kind, file_id, text, now_utc(config))`,
  продлить `db.start_draft(student.user_id, lesson_id, DraftKind::Submission, draft_expires(config))`,
  `Screen::new(format!("📥 Добавлено к уроку {}, {}. Всего: {count}", lesson.title, moment), submit_keyboard(lesson_id))`.
- `submit_done`: `finish_submission`; `Ok(reply)` → `Screen::new(reply.message, none())`;
  `Err(refusal)` → `Screen::new(refusal.text(), none())`.

**Steps:**
1. `src/bot/materials.rs`:
   - `fn material_of` (строка 192) → `pub(super) fn material_of` (сигнатура
     `Option<(MaterialKind, Option<&str>, Option<&str>)>` не меняется);
   - `attach()` (строка 144): после получения черновика заменить `if kind == DraftKind::Link`
     на match: `DraftKind::Link` → `stream::save` (как сейчас); `DraftKind::Homework` →
     `return super::homework::attach(config, db, lesson_id, msg).await.map(Some);`
     `DraftKind::Submission` → `return Ok(None);` (у репетитора не бывает);
     `DraftKind::Materials` → существующее тело. **Без этой ветки сообщения репетитора
     с черновиком Homework сохранялись бы как материалы.**
   - `on_message` (строка 95): после блока репетитора и `if !msg.chat.is_private() { return Ok(()); }`,
     получив `role` (существующий код), перед отправкой `hint(&role)` добавить:
     ```rust
     if let Role::Student(student) = &role {
         let reply = super::homework::attach_submission(&config, &db, student, &msg)
             .await
             .unwrap_or_else(|err| {
                 log::error!("Не удалось сохранить работу: {err:#}");
                 Some(Screen::new("Что-то пошло не так, попробуйте ещё раз", InlineKeyboardMarkup::default()))
             });
         if let Some(reply) = reply {
             bot.send_message(msg.chat.id, reply.text).reply_markup(reply.keyboard).await?;
             return Ok(());
         }
     }
     ```
     Подсказки без черновика (`hint`, `STUDENT_HINT`, `STRANGER_HINT`) не менять —
     их пинят тесты `hint_by_role` и `welcome_by_role`.
2. Создать `src/bot/homework.rs` с функциями и текстами выше; подключить в `src/bot/mod.rs`.
3. `src/bot/lessons.rs::lesson_screen`: после `let materials = db.material_count(...)`
   (строка 167) добавить `let homework = db.homework_count(lesson.id).await?;` и
   `let works = db.work_count(lesson.id).await?;`. Строки (после строки материалов):
   `if homework > 0 { lines.push(format!("📝 Задание: {homework}")); }`,
   `if works > 0 { lines.push(format!("📥 Работы: {works}")); }`. Кнопки:
   - в ветке `None` (не locked): после ряда «📎 Материалы» добавить ряд
     `button("📝 ДЗ", Action::AttachHomework { lesson_id })`;
   - в ветке `Some(reason)` (прошёл/отменён): если `lesson.status != LessonStatus::Cancelled`
     (т.е. урок просто прошёл) — ряд «📝 ДЗ» (`AttachHomework`); у отменённого кнопки нет;
   - в обеих ветках при `works > 0` — ряд `button("Показать работы", Action::ShowWorks { lesson_id })`
     (просмотр работ разрешён в любом статусе, как «📎 Показать материалы»).
4. `src/bot/lessons.rs::my_screen`: в цикле после кнопки материалов (строка 311) добавить:
   ```rust
   if db.homework_count(lesson_id).await? > 0 {
       row.push(button(format!("📝 {day}"), Action::ShowHomework { lesson_id }));
   }
   ```
5. `src/bot/flow.rs`:
   - в `on_callback` рядом с ветками `ShowMaterials` (строки 83–93) добавить ветки
     репетитора (файлы новыми сообщениями, нажатое не редактируется):
     ```rust
     (Role::Tutor, Action::ShowHomework { lesson_id }) => {
         let reply = homework::show(&bot, &db, config.id, None, lesson_id).await;
         answer(&bot, &q, Some(reply_or_log(reply, action).as_str())).await;
         Ok(())
     }
     (Role::Tutor, Action::ShowWorks { lesson_id }) => {
         let reply = homework::show_works(&bot, &db, config.id, None, lesson_id).await;
         answer(&bot, &q, Some(reply_or_log(reply, action).as_str())).await;
         Ok(())
     }
     ```
   - ветки ученика (добавить до `(Role::Student(student), Action::CantCome ...)`):
     `ShowHomework` и `ShowWorks` — сначала файлы новыми сообщениями и toast, затем
     нажатое сообщение редактируется в меню (согласованный план: ветки ученика
     редактируют нажатое сообщение):
     ```rust
     (Role::Student(student), Action::ShowHomework { lesson_id }) => {
         let user_id = student.user_id;
         let reply = homework::show(&bot, &db, user_id, Some(&student), lesson_id).await;
         answer(&bot, &q, Some(reply_or_log(reply, action).as_str())).await;
         let Some(message) = &q.message else { return Ok(()) };
         let screen = homework::student_menu(&config, &db, &student, lesson_id)
             .await
             .unwrap_or_else(|err| {
                 log::error!("Не удалось обработать нажатие {action}: {err:#}");
                 Screen::notice("Что-то пошло не так, попробуйте ещё раз", None)
             });
         edit(&bot, message.chat().id, message.id(), screen).await
     }
     ```
     `ShowWorks` — то же, но `homework::show_works(...)` и после отправки редактировать
     в `homework::student_menu(...)` (меню сохраняется). `BeginSubmission` и
     `SubmissionDone` — answer None, затем edit в `homework::submit_screen(&config, &db, &student, lesson_id)`
     / `homework::submit_done(&bot, &config, &db, &student, lesson_id)` (образец ветки
     `(Role::Tutor, action)` со `unwrap_or_else` + `Screen::notice`, строки 94–108).
   - в `tutor_screen` заменить заглушки задачи 3 на:
     ```rust
     Action::AttachHomework { lesson_id } => homework::attach_screen(config, db, lesson_id, None).await,
     Action::HomeworkDone { lesson_id } => homework::done(bot, config, db, lesson_id).await,
     Action::ClearHomework { lesson_id } => homework::clear(config, db, lesson_id).await,
     // Обрабатываются в on_callback без смены экрана.
     Action::ShowHomework { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
     Action::ShowWorks { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
     // Кнопки ученика: у репетитора их быть не должно.
     Action::BeginSubmission { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
     Action::SubmissionDone { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
     ```
   - импорт `use super::homework;`.
6. `src/bot/commands.rs`: doc-комментарий `Command::My` (строка 33) →
   `/// Мои уроки и ДЗ: ученику ближайшие, репетитору на сегодня`. Это обновляет `/help`
   обеим ролям (`help_text` собирается из описаний команд, строка 71). Тексты
   `STUDENT_HINT`/`welcome` не трогать (пины тестов).
7. Тесты:
   - в `src/bot/homework.rs` tests (обвязка `open`/`config`/`student` — образец
     `src/bot/flow.rs` tests строки 483–502 и `src/service/lessons.rs` tests):
     `attach_screen` начинает черновик `Homework` и показывает «Прикреплено: 0»;
     прошедший урок (через `db.add_lessons` с прошедшим интервалом) — экран Ok;
     отменённый — текст «Урок отменён»; `submit_screen` чужой урок → «Урок не найден»,
     отменённый → «Урок отменён», свой → черновик `Submission`;
     `attach_submission` без черновика → `None`, с черновиком сохраняет работу
     (`student_work_count` == 1) и продлевает черновик; `student_menu` при пустом
     задании → «Задания нет», при задании — кнопка («Сдать работу», `hb:{id}`).
   - в `src/bot/lessons.rs` tests добавить тест карточки (хелперы `rows`/`pairs` уже
     есть, строки 380–401; базу открыть как в flow tests): урок с `add_homework` ×1 и
     `add_work` ×1 → строки содержат «📝 Задание: 1» и «📥 Работы: 1», кнопки содержат
     («📝 ДЗ», `hw:{id}`) и («Показать работы», `hr:{id}`); у прошедшего урока «📝 ДЗ»
     есть; у отменённого «📝 ДЗ» нет, «Показать работы» есть; `my_screen` при
     `homework > 0` содержит кнопку («📝 {day}», `ho:{id}`).

**Tests and gates:**
- `cargo test bot::homework` и `cargo test bot::lessons`
- `cargo test`
- `cargo clippy --all-targets -- -D warnings`
- `cargo fmt --check`

**Коммит:** `bot: homework screens for tutor and student` (файлы: `src/bot/homework.rs`, `src/bot/mod.rs`, `src/bot/materials.rs`, `src/bot/lessons.rs`, `src/bot/flow.rs`, `src/bot/commands.rs`).

---

### Task 6: Веб-API ДЗ

**Goal:** 6 роутов, счётчики `homework`/`works` в `LessonDto` (репетитору всего работ,
ученику своих), веб-тесты ролей/отказов/группы проходят. Non-goals: webapp (задача 7).

**Files:**
- `src/web/dto.rs` — поля, `new`/`load`/`load_all`, JSON-пины.
- `src/web/routes/mod.rs` — 6 роутов.
- `src/web/routes/lessons.rs` — `start_homework`, `clear_homework` (репетитор) + тесты.
- `src/web/routes/my.rs` — `send_homework`, `submit_homework`, `finish_homework`, `send_works` + тесты; обновить вызов `load_all`.

**Образцы:** `start_materials` (`src/web/routes/lessons.rs:36`):
```rust
pub async fn start_materials(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    service::lessons::start_materials(&state.config, &state.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}
```
`send_materials` (`src/web/routes/my.rs:51`) — образец для `send_homework`/`send_works`
(`Caller`, match по `caller.role`: `Tutor` → `None`, `Student(student)` → `Some(student)`,
`Stranger` → `Err(ApiError::Forbidden(auth::STRANGER))`; ответ `Json(Message { message: reply.message })`,
`Message` — `my.rs:22`). Тесты-образцы: `materials_start` (`lessons.rs:935`),
`send_materials_endpoint` (`my.rs:211`), обвязка `src/web/testing.rs`
(`app(name)`, `call(router, method, uri, user_id, body)`, `student`, `book`, `tomorrow`,
`iso`, `TUTOR_ID` = 1; недостижимый Bot API → `delivered: false`).

**Steps:**
1. `src/web/dto.rs`:
   - в `LessonDto` после `materials` (строка 22) добавить `pub homework: i64, pub works: i64`;
   - `new` → `pub fn new(config: &Config, lesson: &LessonDetails, materials: i64, homework: i64, works: i64) -> Self`;
   - `load` → `pub async fn load(config: &Config, db: &Db, lesson: &LessonDetails, student: Option<&Student>) -> anyhow::Result<Self>`:
     `materials = db.material_count`, `homework = db.homework_count`,
     `works = match student { Some(s) => db.student_work_count(lesson.id, s.id).await?, None => db.work_count(lesson.id).await? }`;
   - `load_all` → `pub async fn load_all(config: &Config, db: &Db, lessons: &[LessonDetails], student: Option<&Student>) -> anyhow::Result<Vec<Self>>` (порядок сохраняется);
   - обновить все вызовы: `routes/lessons.rs:53` (`week`) и `:73` (`lesson`) → `None`;
     `routes/my.rs:34` (`lessons`) → `Some(&student)`;
   - JSON-пины: в `lesson_dto_shape` вызовы `new` получают два новых аргумента
     (`2, 0, 0` и `0, 0, 0`), в ожидаемый JSON добавить `"homework": 0, "works": 0`;
     аналогично добавить `"homework": 0, "works": 0` в пины `week_lists_lessons`
     (`lessons.rs:356`), `lesson_card` (`lessons.rs:449`), `my_lists_own_and_group_lessons`
     (`my.rs:116`).
2. `src/web/routes/mod.rs` — добавить в `api()` (рядом с materials-роутами):
   ```rust
   .route("/lessons/{id}/homework/start", post(lessons::start_homework))
   .route("/lessons/{id}/homework/send", post(my::send_homework))
   .route("/lessons/{id}/homework/clear", post(lessons::clear_homework))
   .route("/lessons/{id}/homework/submit", post(my::submit_homework))
   .route("/lessons/{id}/homework/finish", post(my::finish_homework))
   .route("/lessons/{id}/homework/works/send", post(my::send_works))
   ```
3. `src/web/routes/lessons.rs`:
   ```rust
   pub async fn start_homework(State(state): State<AppState>, _tutor: Tutor, ApiPath(id): ApiPath<i64>) -> Result<StatusCode, ApiError> {
       service::homework::start_homework(&state.config, &state.db, id).await??;
       Ok(StatusCode::NO_CONTENT)
   }
   pub async fn clear_homework(State(state): State<AppState>, _tutor: Tutor, ApiPath(id): ApiPath<i64>) -> Result<StatusCode, ApiError> {
       let Some(lesson) = state.db.lesson(id).await? else {
           return Err(Refusal::NotFound("Урок не найден").into());
       };
       if let Some(reason) = service::homework::homework_locked(&state.config, &lesson) {
           return Err(Refusal::Locked(reason).into());
       }
       state.db.clear_homework(id).await?;
       Ok(StatusCode::NO_CONTENT)
   }
   ```
4. `src/web/routes/my.rs`:
   ```rust
   pub async fn send_homework(State(state): State<AppState>, caller: Caller, ApiPath(lesson_id): ApiPath<i64>) -> Result<Json<Message>, ApiError>
   // зеркало send_materials, вызов service::homework::send_homework(&state.bot, &state.db, caller.user.id, student, lesson_id).await??
   pub async fn submit_homework(State(state): State<AppState>, StudentCaller(student): StudentCaller, ApiPath(lesson_id): ApiPath<i64>) -> Result<StatusCode, ApiError>
   // service::homework::start_submission(&state.config, &state.db, &student, lesson_id).await??; NO_CONTENT
   pub async fn finish_homework(State(state): State<AppState>, StudentCaller(student): StudentCaller, ApiPath(lesson_id): ApiPath<i64>) -> Result<Json<Message>, ApiError>
   // service::homework::finish_submission(&state.bot, &state.config, &state.db, &student, lesson_id).await?? → Message { message: reply.message }
   pub async fn send_works(State(state): State<AppState>, caller: Caller, ApiPath(lesson_id): ApiPath<i64>) -> Result<Json<Message>, ApiError>
   // зеркало send_homework, вызов service::homework::send_works
   ```
5. Тесты (зеркала материалов; `err(text) = json!({"error": text})`):
   - `lessons.rs` `homework_start`: зеркало `materials_start` — 204 + `db.draft(TUTOR_ID, Utc::now())` == `Some((id, DraftKind::Homework))`; несуществующий → 404 «Урок не найден»; `abc` → 400 «Неверный запрос»; ученик → 403 `TUTOR_ONLY`; без подписи → 401 `NO_AUTH`; отменённый → 409 «Урок отменён»; **прошедший урок → 204** (создать через `db.add_lessons` с прошедшим интервалом или `book` + сдвиг: проще `state.db.add_lessons(Who::Student(ivan.id), &[UtcInterval::new(now-2h, now-1h)])`).
   - `lessons.rs` `homework_clear`: 204 и `homework_count` == 0 после `add_homework`; отменённый → 409 «Урок отменён»; несуществующий → 404; роли 401/403; `abc` → 400.
   - `my.rs` `homework_send`: зеркало `send_materials_endpoint` — пусто → 404 «Задания нет»; после `add_homework` ученику своего урока → 200 `{"message": "Не всё задание удалось отправить"}`; чужой урок ученику → 404 «Урок не найден»; репетитору чужой → 200; посторонний (777) → 403 `STRANGER`; `x` вместо id → 400; **прошедший урок разрешён**.
   - `my.rs` `homework_submit_finish`: ученик свой урок submit → 204 + черновик `Submission`; чужой → 404; отменённый → 409 «Урок отменён»; репетитор → 403 `STUDENT_ONLY`; без подписи → 401; finish без работ → 200 `{"message": "Вы ничего не прикрепили"}`; после `db.add_work` finish → 200 `{"message": "Работы отправлены репетитору"}` и черновик стёрт.
   - `my.rs` `homework_works_send`: пусто → 404 «Работ нет»; после работ ученику → 200 `{"message": "Не все работы удалось отправить"}`; репетитору → 200; чужой урок ученику → 404; посторонний → 403 `STRANGER`.
   - `my.rs` `homework_group_and_counters`: групповой урок, два участника; каждый сдаёт по работе (`add_work`); `GET /api/my` одним учеником → у урока `"works": 1`, `"homework": N`; `GET /api/lessons/{id}` репетитором → `"works": 2`; `works/send` ученику шлёт только его (200), репетитору — все (200).

**Tests and gates:**
- `cargo test web::routes::lessons::tests::homework` и `cargo test web::routes::my::tests::homework`, `cargo test web::dto`
- `cargo test`
- `cargo clippy --all-targets -- -D warnings`
- `cargo fmt --check`
- `pnpm --dir webapp build` (типы webapp ещё не обновлены, но сборка должна проходить как раньше)

**Коммит:** `web: homework endpoints and lesson counters` (файлы: `src/web/dto.rs`, `src/web/routes/mod.rs`, `src/web/routes/lessons.rs`, `src/web/routes/my.rs`).

---

### Task 7: Webapp — ДЗ на экранах урока и «Мои уроки»

**Goal:** ученик получает задание, запускает сдачу и смотрит свои работы; репетитор
задаёт/показывает/чистит ДЗ и смотрит работы; typecheck и сборка проходят.
Non-goals: загрузка файлов через веб (файлы шлются боту в чат, `file_id`).

**Files:**
- `webapp/src/types.ts` — `Lesson` + поля.
- `webapp/src/api.ts` — 6 методов.
- `webapp/src/views/MyView.vue` — кнопки ученика.
- `webapp/src/views/LessonView.vue` — блок ДЗ репетитора.

**Образцы:** `api.sendMaterials`/`startMaterials` (`webapp/src/api.ts:85,105`),
`run(id, call)` и `notes` в `MyView.vue` (строки 31–44), `confirm`/`haptic` из
`../telegram` (`confirm(text): Promise<boolean>`), Bootstrap-классы кнопок
`btn btn-outline-secondary btn-sm` / `btn btn-primary`.

**Steps:**
1. `types.ts`: в `Lesson` после `materials` (строка 41):
   ```ts
   /** число заданий ДЗ */
   homework: number
   /** число работ: репетитору всего, ученику его собственных */
   works: number
   ```
2. `api.ts`: в блок «ученик» добавить:
   ```ts
   /** Ученику и репетитору: бот пришлёт задание в чат. */
   sendHomework: (lessonId: number) => request<Message>('POST', `/lessons/${lessonId}/homework/send`),
   /** Ученик: начать сдачу (черновик), файлы шлются боту в чат. */
   submitHomework: (lessonId: number) => request<void>('POST', `/lessons/${lessonId}/homework/submit`),
   /** Ученик: конец сдачи, репетитор получит уведомление. */
   finishHomework: (lessonId: number) => request<Message>('POST', `/lessons/${lessonId}/homework/finish`),
   /** Ученику его работы, репетитору все. */
   sendWorks: (lessonId: number) => request<Message>('POST', `/lessons/${lessonId}/homework/works/send`),
   ```
   в блок «репетитор: уроки»:
   ```ts
   startHomework: (lessonId: number) => request<void>('POST', `/lessons/${lessonId}/homework/start`),
   clearHomework: (lessonId: number) => request<void>('POST', `/lessons/${lessonId}/homework/clear`),
   ```
3. `MyView.vue`:
   - состояние сдачи: `const submitting = ref<Record<number, boolean>>({})`;
   - `sendHomework(l)` → `run(l.id, () => api.sendHomework(l.id))`; `sendWorks(l)` → `run(l.id, () => api.sendWorks(l.id))`;
   - `async function submitHomework(l: Lesson)`: guard `pending`; `pending.value = l.id`;
     try `await api.submitHomework(l.id)`; `notes.value[l.id] = { text: 'Пришлите файлы боту в чат, затем нажмите «Готово»', ok: true }`;
     `submitting.value[l.id] = true`; `haptic('success')`; catch — `notes` с `errorText(err)`, `haptic('error')`; finally `pending.value = null`;
   - `async function finishHomework(l: Lesson)`: `await run(l.id, () => api.finishHomework(l.id))`; `submitting.value[l.id] = false`;
   - кнопки в ряду (после «📎 Материалы»):
     ```html
     <button v-if="l.homework > 0" class="btn btn-outline-secondary btn-sm" :disabled="pending !== null" @click="sendHomework(l)">📝 ДЗ</button>
     <button v-if="l.homework > 0 && l.status !== 'cancelled' && !submitting[l.id]" class="btn btn-outline-secondary btn-sm" :disabled="pending !== null" @click="submitHomework(l)">Сдать ДЗ</button>
     <button v-if="submitting[l.id]" class="btn btn-primary btn-sm" :disabled="pending !== null" @click="finishHomework(l)">Готово</button>
     <button v-if="l.works > 0" class="btn btn-outline-secondary btn-sm" :disabled="pending !== null" @click="sendWorks(l)">Мои работы</button>
     ```
     Условие «не отменён» — именно `l.status !== 'cancelled'`, **не** `l.locked === null`:
     прошедший урок сдавать можно.
4. `LessonView.vue`:
   - импорт `confirm` из `../telegram`, `errorText` уже есть; состояние `const note = ref<{ text: string; ok: boolean } | null>(null)` и `const pending = ref(false)`;
   - хелпер `async function run(call: () => Promise<Message | void>, after?: () => void)`: guard pending; try awaited call; если результат с `message` — `note.value = { text: message, ok: true }`; catch — `note.value = { text: errorText(err), ok: false }`; finally pending false; после успеха вызвать `after?.()`;
   - действия: `startHomework` → `run(() => api.startHomework(lesson.id), () => { note.value = { text: 'Пришлите задание боту в чат, затем нажмите «Готово» в чате', ok: true } })`;
     `showHomework` → `run(() => api.sendHomework(lesson.id))`;
     `clearHomework` → `if (await confirm('Удалить задание к этому уроку?')) run(() => api.clearHomework(lesson.id), load)`;
     `showWorks` → `run(() => api.sendWorks(lesson.id))`;
   - блок ДЗ для `lesson.status !== 'cancelled'` (включая прошедшие; заменить комментарий
     «задача 19», строка 56):
     ```html
     <template v-if="lesson.status !== 'cancelled'">
       <p v-if="lesson.homework > 0" class="mb-2">📝 Задание: {{ lesson.homework }}</p>
       <p v-if="lesson.works > 0" class="mb-2">📥 Работы: {{ lesson.works }}</p>
       <section class="d-flex flex-wrap gap-2 mt-3">
         <button class="btn btn-outline-secondary" :disabled="pending" @click="startHomework">Добавить ДЗ</button>
         <button v-if="lesson.homework > 0" class="btn btn-outline-secondary" :disabled="pending" @click="showHomework">Показать ДЗ</button>
         <button v-if="lesson.homework > 0" class="btn btn-outline-danger" :disabled="pending" @click="clearHomework">Очистить</button>
         <button v-if="lesson.works > 0" class="btn btn-outline-secondary" :disabled="pending" @click="showWorks">📥 Работы: {{ lesson.works }}</button>
       </section>
     </template>
     ```
     (существующий `RouterLink` «Перенести» остаётся в своём ряду; строку «📥 Работы»
     можно показывать и у отменённого урока — работы сохраняются; кнопки действий —
     только неотменённым). Под блоком вывести `note` (`text-body-secondary` / `text-danger-emphasis`,
     образец `MyView.vue:83`). После `clearHomework` перезагрузить карточку (`load`),
     чтобы счётчики обновились.
5. Проверить, что других мест, где конструируется `Lesson` вручную, нет (тип приходит
   только с сервера) — typecheck это подтвердит.

**Tests and gates:**
- `pnpm --dir webapp build` (vue-tsc --noEmit && vite build)
- `cargo test` (без изменений Rust, но гейт общий)
- `cargo clippy --all-targets -- -D warnings`
- `cargo fmt --check`

**Коммит:** `webapp: homework on lesson and my screens` (файлы: `webapp/src/types.ts`, `webapp/src/api.ts`, `webapp/src/views/MyView.vue`, `webapp/src/views/LessonView.vue`).

---

### Task 8: Документация и финальные гейты

**Goal:** `PROGRESS.md` описывает готовую функцию и таблицу Action; `src/RELEASES.md`
получает новую запись сверху; все гейты проходят на всём крейте и webapp.
Non-goals: менять код; менять заголовки выложенных записей RELEASES.

**Files:**
- `PROGRESS.md` — новый раздел, строки таблицы Action, список таблиц базы, дата/счётчик тестов в шапке.
- `src/RELEASES.md` — новая запись сверху.

**Конвенции (читать файлы целиком перед правкой):**
- `PROGRESS.md`: разделы «### <Название> (`src/...`)» в «## Готово»; таблица Action
  «| Вариант | Пример |» (строки 227–252); шапка «Состояние на <дата>. Все <N> теста проходят (`cargo test`).» (строка 3).
- `src/RELEASES.md`: запись `## ГГГГ-ММ-ДД` (второй за день — `.2`) **в самом верху над
  остальными**, под шапкой-инструкцией; обычный текст без разметки, коротко, без
  технических слов, пункты через «•»; заголовки существующих записей не менять
  (иначе бот разошлёт их повторно, `src/releases.rs`).

**Steps:**
1. `PROGRESS.md`:
   - шапка: дата текущего дня, число тестов из вывода `cargo test` (строка «test result: ok. N passed» — просуммировать по всем бинарям/модулям, как раньше);
   - в разделе «### База» (строка 49) добавить `homework`, `homework_works` в список таблиц и упомянуть расширенный CHECK `material_drafts` (`materials`, `link`, `homework`, `submission`);
   - новый раздел после «### Материалы к уроку»:
     ```markdown
     ### Домашнее задание (`src/service/homework.rs`, `src/bot/homework.rs`)
     - ДЗ — вторая часть урока помимо материалов: репетитор задаёт задание, ученик
       прикрепляет готовую работу, репетитор получает уведомление и смотрит работы.
     - ДЗ доступно для любого неотменённого урока, включая прошедшие (`homework_locked`:
       блокирует только отмена, в отличие от `locked` у материалов). С напоминаниями
       ДЗ не рассылается: ученик получает задание при назначении и по кнопке «📝 ДЗ».
     - Таблицы `homework` (задание, зеркало `materials` без `sent`) и `homework_works`
       (работы, `student_id`); у группового урока каждый участник сдаёт свою работу.
       Черновики те же `material_drafts`, виды `homework` (репетитор) и `submission`
       (ученик), 30 минут (`DRAFT_MINUTES`), продлеваются каждым сообщением.
     - Репетитор: «📝 ДЗ» в карточке урока → экран прикрепления («Готово», «Показать»,
       «Очистить»). «Готово» с N>0 шлёт каждому получателю урока «К уроку … задано
       домашнее задание» с кнопкой «📝 ДЗ» (`assign_notice`). Забытый черновик истекает
       молча, работы сохраняются и видны в счётчиках карточки.
     - Ученик: «📝 день время» в `/my` (`ShowHomework`) — задание приходит новыми
       сообщениями, нажатое становится меню «Сдать работу» / «Мои работы». Сдача —
       черновик `submission`: сообщения ученика в личном чате сохраняются как работы
       («📥 Добавлено… Всего N»), «Готово» (`finish_submission`) шлёт репетитору
       «{имя} сдал ДЗ к уроку …» (у группового — с названием группы) с кнопкой
       «Открыть урок»; ответ ученику «Работы отправлены репетитору» / «Вы ничего не прикрепили».
     - Карточка урока: строки «📝 Задание: N», «📥 Работы: M», кнопка «Показать работы»
       при M>0 (в любом статусе); «📝 ДЗ» у неотменённых, включая прошедшие.
     - Веб: `POST /api/lessons/{id}/homework/{start,send,clear,submit,finish,works/send}`;
       `LessonDto.homework` и `LessonDto.works` (репетитору всего работ, ученику своих).
       В webapp — блок ДЗ в карточке урока и кнопки «📝 ДЗ», «Сдать ДЗ», «Готово»,
       «Мои работы» в «Мои уроки». Файлы по-прежнему шлются боту в чат (`file_id`).
     ```
   - в таблицу Action после `ShowMaterials` добавить строки:
     ```markdown
     | `AttachHomework` | `hw:7` |
     | `HomeworkDone` | `hf:7` |
     | `ClearHomework` | `hz:7` |
     | `ShowHomework` | `ho:7` |
     | `BeginSubmission` | `hb:7` |
     | `SubmissionDone` | `hd:7` |
     | `ShowWorks` | `hr:7` |
     ```
2. `src/RELEASES.md`: вставить сразу после шапки-инструкции (перед `## 2026-11-13`),
   дата — день выкладки (если запись за этот день уже есть — `.2`):
   ```markdown
   ## 2026-11-16
   Появилось домашнее задание.

   • Репетитор задаёт ДЗ к любому неотменённому уроку, в том числе прошедшему: кнопка «📝 ДЗ» в карточке урока.
   • Ученик получает задание сразу и может открыть его кнопкой «📝 ДЗ» в /my.
   • Ученик присылает боту готовую работу и нажимает «Готово» — репетитор получает уведомление.
   • Работы видны в карточке урока; у группового занятия каждый сдаёт свою работу.
   • В приложении то же самое: задать, показать, сдать и посмотреть работы.
   ```
3. Финальные гейты на всём репозитории.

**Tests and gates:**
- `cargo test`
- `cargo clippy --all-targets -- -D warnings`
- `cargo fmt --check`
- `pnpm --dir webapp build`

**Коммит:** `docs: homework feature progress and release note` (файлы: `PROGRESS.md`, `src/RELEASES.md`).

---

## Risks

- **Порядок callback/сервис.** Отступление от согласованного порядка сборки (callback
  раньше сервиса) вынуждено зависимостью `assign_notice` → `Action::ShowHomework`.
  Цена — временные ветки-заглушки в `tutor_screen` (задача 3), которые задача 5 обязана
  заменить. Отвергнутая альтернатива: слить callback в задачу бота — тогда сервис не
  компилируется до бота, и порядок сборки ломается сильнее.
- **Пересборка `material_drafts`.** `ALTER TABLE ... RENAME` безопасен только потому,
  что на таблицу никто не ссылается. Не добавлять `defer_foreign_keys` (не нужен) и не
  переносить сюда паттерн пересборки `lessons` из миграции групп. Если тест миграции
  падает на FK — проверять, что копия строк идёт до `DROP`.
- **`materials::attach` обязан ветвиться по `DraftKind::Homework`**, иначе сообщения
  репетитора во время задания уйдут в `materials`. Это место легко пропустить:
  согласованный план упоминает только перехват `Submission`.
- **Правило блокировки.** Везде в путях ДЗ (бот `clear`, веб `clear`, `start_submission`,
  `finish_submission`, `attach`/`attach_submission`) использовать `homework_locked`,
  а не `service::locked`: прошедший урок разрешён. `service::locked` остаётся у материалов.
- **Семантика `works` в DTO зависит от вызывающего.** Смена сигнатур `load`/`load_all`
  задевает три места вызова и все JSON-пины (dto.rs, lessons.rs, my.rs) — пропустить
  хоть один значит уронить `cargo test`.
- **`PREFIXES` должен стать ровно 35**, иначе разбор лишних/недостающих полей сломается
  молча (тесты `wrong_field_count_is_rejected` поймают только добавленные случаи).
- **sqlx `migrate!` вшивает миграции на компиляции**: после добавления файла нужен
  rebuild (cargo делает сам); тест миграции использует `run_to(20261030000000)` —
  последняя версия до новой.
- Черновик один на пользователя (`user_id` PK): запуск сдачи учеником заменяет его
  черновик, запуск задания репетитором — черновик репетитора (включая `link`). Это
  существующее поведение `start_draft`, оно сохраняется.

## Open questions

Все вопросы закрыты допущениями; блокирующих нет.

1. **«К урокам» в меню ученика.** В согласованном плане меню «Сдать работу» / «Мои
   работы» / «К урокам», но действия для экрана `/my` в `Action` нет, а таблица кодов
   фиксирована (7 вариантов, 28→35). Допущение: «К урокам» — строка-подсказка
   «Ваши уроки: /my» в `student_menu`, не кнопка. Новых вариантов Action не добавлять.
2. **Тексты успешной отправки задания/работ** в плане не заданы. Допущение: зеркала
   материалов — «Задание отправлено» / «Не всё задание удалось отправить», «Работы
   отправлены» / «Не все работы удалось отправить» (запинены в задаче 4).
3. **`finish_submission` перепроверяет получателя и отмену** перед `end_draft` (зеркало
   `start_submission`). Если урок отменили пока ученик сдавал, он получит «Урок отменён»,
   но уже прикреплённые работы останутся в базе и счётчиках — это согласуется с
   решением 3 согласованного плана.
4. **`student_work_count`** добавлен сверх списка методов согласованного плана: он нужен
   для `works` ученика в DTO и счётчика «Прикреплено» на экране сдачи. Остальные методы
   — точно по списку.
5. **Дата записи RELEASES** — день фактической выкладки (в примере 2026-11-16); если
   за день уже есть запись — суффикс `.2`. Заголовки старых записей не менять.
6. **Ответ `homework/clear`** — 204 без тела (образец `homework/start`); webapp
   `clearHomework` типизирован `request<void>`.
