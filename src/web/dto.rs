//! JSON-представления уроков и «кого записываем» для API.
use crate::{
    config::Config,
    db::{Db, ViewerId},
    models::{
        Attendance, ConsumptionHistory, ConsumptionReason, Group, LessonDetails, LessonStatus,
        Payment, PendingConsumption, Student, Who,
    },
    service::{locked, payments::{LessonPaid, PaymentDetails}},
};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

/// Effective zone of a student or parent caller: the stored `users.timezone`
/// when it parses, otherwise the global tutor zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewerTz {
    pub tz: Tz,
    pub stored: bool,
}

impl ViewerTz {
    /// Reads the per-user zone through the role record. Pass `students.id` or
    /// `parents.id`, never `users.id`: a recycled synthetic id belongs to a
    /// different account after Telegram linking. Call only for student/parent;
    /// the tutor uses `BehaviorSettings.timezone` directly and never reads the
    /// column.
    pub async fn load(db: &Db, fallback: Tz, viewer: ViewerId) -> anyhow::Result<Self> {
        let stored = match db.viewer_timezone(viewer).await? {
            Some(value) => value.parse::<Tz>().ok(),
            None => None,
        };
        Ok(match stored {
            Some(tz) => Self { tz, stored: true },
            None => Self { tz: fallback, stored: false },
        })
    }
}

/// Converts a UTC instant to the viewer-local naive time.
pub fn local(tz: Tz, at: DateTime<Utc>) -> NaiveDateTime {
    at.with_timezone(&tz).naive_local()
}

#[derive(Debug, Clone, Serialize)]
pub struct LessonDto {
    pub id: i64,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub title: String,
    pub series_id: Option<i64>,
    pub status: &'static str,
    pub student_id: Option<i64>,
    pub group_id: Option<i64>,
    pub stream_url: Option<String>,
    /// Ссылка на доску ученика или группы; null, если не задана.
    pub board_url: Option<String>,
    /// Отметка о посещении: "attended" | "absent"; null, пока репетитор не отметил.
    pub attendance: Option<Attendance>,
    pub materials: i64,
    pub homework: i64,
    /// Срок сдачи ДЗ в поясе зрителя; `null` — срок не задан.
    pub homework_due: Option<NaiveDateTime>,
    /// Сдано ли ДЗ тем, для кого собран DTO: ученику — его сдача («Готово»),
    /// родителю — сдача всех его детей в уроке; репетитору — `false`.
    pub homework_submitted: bool,
    /// Работы: репетитору всего, ученику его собственных.
    pub works: i64,
    /// Назначенные тесты: репетитору все к уроку, ученику его.
    pub tests: i64,
    /// Статус оплаты: "paid" | "unpaid" | "no_invoices" | "consumed" | "pending".
    /// Будущий урок — покрытие по счетам, прошлый — журнал списаний; у группы —
    /// свод по активным участникам.
    pub payment_status: &'static str,
    pub locked: Option<&'static str>,
}

impl LessonDto {
    #[cfg(test)]
    pub fn new(
        config: &Config,
        lesson: &LessonDetails,
        materials: i64,
        homework: i64,
        works: i64,
        tests: i64,
        payment_status: LessonPaid,
        homework_submitted: bool,
    ) -> Self {
        Self::new_in(
            config.behavior().timezone,
            config,
            lesson,
            materials,
            homework,
            works,
            tests,
            payment_status,
            homework_submitted,
        )
    }

    /// Builds the DTO with `start`/`end`/`homework_due` in `tz`.
    pub fn new_in(
        tz: Tz,
        config: &Config,
        lesson: &LessonDetails,
        materials: i64,
        homework: i64,
        works: i64,
        tests: i64,
        payment_status: LessonPaid,
        homework_submitted: bool,
    ) -> Self {
        LessonDto {
            id: lesson.id,
            start: local(tz, lesson.starts_at),
            end: local(tz, lesson.ends_at),
            title: lesson.title.clone(),
            series_id: lesson.series_id,
            status: match lesson.status {
                LessonStatus::Active => "active",
                LessonStatus::Cancelled => "cancelled",
            },
            student_id: lesson.student_id,
            group_id: lesson.group_id,
            stream_url: lesson.stream_url.clone(),
            board_url: lesson.board_url.clone(),
            attendance: lesson.attendance,
            materials,
            homework,
            homework_due: lesson.homework_due.map(|due| local(tz, due)),
            homework_submitted,
            works,
            tests,
            payment_status: payment_status.code(),
            locked: locked(config, lesson),
        }
    }

    pub async fn load(
        config: &Config,
        db: &Db,
        lesson: &LessonDetails,
        student: Option<&Student>,
    ) -> anyhow::Result<Self> {
        Self::load_in(config.behavior().timezone, config, db, lesson, student).await
    }

    pub async fn load_in(
        tz: Tz,
        config: &Config,
        db: &Db,
        lesson: &LessonDetails,
        student: Option<&Student>,
    ) -> anyhow::Result<Self> {
        let materials = db.material_count(lesson.id).await?;
        let homework = db.homework_count(lesson.id).await?;
        let works = match student {
            Some(s) => db.student_work_count(lesson.id, s.id).await?,
            None => db.work_count(lesson.id).await?,
        };
        let tests = match student {
            Some(s) => db.student_lesson_test_count(lesson.id, s.id).await?,
            None => db.lesson_test_count(lesson.id).await?,
        };
        let homework_submitted = match student {
            Some(s) => db.submission(lesson.id, s.id).await?.is_some(),
            None => false,
        };
        let payment_status = crate::service::payments::lesson_status(config, db, lesson).await?;
        Ok(Self::new_in(
            tz,
            config,
            lesson,
            materials,
            homework,
            works,
            tests,
            payment_status,
            homework_submitted,
        ))
    }

    /// Порядок уроков сохраняется.
    pub async fn load_all(
        config: &Config,
        db: &Db,
        lessons: &[LessonDetails],
        student: Option<&Student>,
    ) -> anyhow::Result<Vec<Self>> {
        Self::load_all_in(config.behavior().timezone, config, db, lessons, student).await
    }

    /// Lesson order is preserved.
    pub async fn load_all_in(
        tz: Tz,
        config: &Config,
        db: &Db,
        lessons: &[LessonDetails],
        student: Option<&Student>,
    ) -> anyhow::Result<Vec<Self>> {
        let mut out = Vec::with_capacity(lessons.len());
        for lesson in lessons {
            out.push(Self::load_in(tz, config, db, lesson, student).await?);
        }
        Ok(out)
    }
}

/// Счёт за пакет занятий; время — в поясе зрителя, `due` — календарная дата.
/// `remaining` — остаток (lessons плюс сумма delta журнала), `receipt_count` — число чеков.
#[derive(Debug, Clone, Serialize)]
pub struct PaymentDto {
    pub id: i64,
    pub student_id: i64,
    pub series_id: Option<i64>,
    pub lesson_id: Option<i64>,
    pub lessons: i64,
    pub amount: i64,
    pub due: NaiveDate,
    pub paid: bool,
    pub paid_at: Option<NaiveDateTime>,
    pub created_at: NaiveDateTime,
    pub remaining: i64,
    pub receipt_count: i64,
}

impl PaymentDto {
    /// Остаток и число чеков читаются из базы. Счёт только что создан или прочитан,
    /// поэтому остаток есть; `None` (параллельное удаление) — запасной lessons.
    pub async fn load(config: &Config, db: &Db, payment: &Payment) -> anyhow::Result<Self> {
        Self::load_in(config.behavior().timezone, db, payment).await
    }

    /// `created_at`/`paid_at` in the viewer's zone; `due` stays a calendar date.
    pub async fn load_in(tz: Tz, db: &Db, payment: &Payment) -> anyhow::Result<Self> {
        Ok(PaymentDto {
            id: payment.id,
            student_id: payment.student_id,
            series_id: payment.series_id,
            lesson_id: payment.lesson_id,
            lessons: payment.lessons,
            amount: payment.amount,
            due: payment.due,
            paid: payment.paid,
            paid_at: payment.paid_at.map(|at| local(tz, at)),
            created_at: local(tz, payment.created_at),
            remaining: db.payment_balance(payment.id).await?.unwrap_or(payment.lessons),
            receipt_count: db.receipt_count(payment.id).await?,
        })
    }
}

/// Сводка текущего счёта для столбца в списке учеников.
#[derive(Debug, Clone, Serialize)]
pub struct PaymentSummary {
    pub id: i64,
    pub lessons: i64,
    pub amount: i64,
    pub due: NaiveDate,
    pub paid: bool,
}

impl From<&Payment> for PaymentSummary {
    fn from(payment: &Payment) -> Self {
        PaymentSummary {
            id: payment.id,
            lessons: payment.lessons,
            amount: payment.amount,
            due: payment.due,
            paid: payment.paid,
        }
    }
}

/// Реквизиты оплаты репетитора: телефон и адрес QR-файла (null, когда не сохранён).
#[derive(Debug, Clone, Serialize)]
pub struct PaymentDetailsDto {
    pub phone: Option<String>,
    pub qr_url: Option<String>,
}

impl From<PaymentDetails> for PaymentDetailsDto {
    fn from(details: PaymentDetails) -> Self {
        PaymentDetailsDto {
            phone: details.phone,
            qr_url: details.qr_url.map(str::to_string),
        }
    }
}

/// Баннер оплат: последний неоплаченный счёт, реквизиты и «чек отправлен».
/// Общая форма `GET /api/my/payments` и родительского маршрута (slice 7).
#[derive(Debug, Clone, Serialize)]
pub struct PaymentsBanner {
    pub payment: Option<PaymentDto>,
    pub details: PaymentDetailsDto,
    pub receipt_sent: bool,
}

impl PaymentsBanner {
    /// Payment times in the viewer's zone.
    pub async fn load_in(
        tz: Tz,
        db: &Db,
        banner: crate::service::payments::PaymentsBanner,
    ) -> anyhow::Result<Self> {
        let payment = match &banner.payment {
            Some(p) => Some(PaymentDto::load_in(tz, db, p).await?),
            None => None,
        };
        Ok(PaymentsBanner {
            payment,
            details: banner.details.into(),
            receipt_sent: banner.receipt_sent,
        })
    }
}

/// Серия для формы создания счёта; `first` уже местная дата
/// (`service::payments::series` переводит её сам).
#[derive(Debug, Clone, Serialize)]
pub struct SeriesDto {
    pub series_id: i64,
    pub title: String,
    pub lessons: i64,
    pub first: NaiveDate,
}

impl From<crate::service::payments::Series> for SeriesDto {
    fn from(series: crate::service::payments::Series) -> Self {
        SeriesDto {
            series_id: series.series_id,
            title: series.title,
            lessons: series.lessons,
            first: series.first,
        }
    }
}

/// Строка журнала списаний для API; время — в местном поясе репетитора.
#[derive(Debug, Clone, Serialize)]
pub struct ConsumptionDto {
    pub id: i64,
    pub payment_id: i64,
    pub lesson_id: Option<i64>,
    pub student_id: i64,
    pub delta: i64,
    pub reason: ConsumptionReason,
    pub created_at: NaiveDateTime,
    pub lesson_start: Option<NaiveDateTime>,
}

impl ConsumptionDto {
    pub fn new(config: &Config, row: &ConsumptionHistory) -> Self {
        ConsumptionDto {
            id: row.id,
            payment_id: row.payment_id,
            lesson_id: row.lesson_id,
            student_id: row.student_id,
            delta: row.delta,
            reason: row.reason,
            created_at: config.local(row.created_at),
            lesson_start: row.lesson_start.map(|at| config.local(at)),
        }
    }
}

/// Очередь «списать или простить»: pending-строка с именем ученика и уроком.
#[derive(Debug, Clone, Serialize)]
pub struct PendingItem {
    pub id: i64,
    pub student_id: i64,
    pub student_name: String,
    pub lesson_id: i64,
    pub lesson_start: NaiveDateTime,
    pub lesson_title: String,
    pub created_at: NaiveDateTime,
}

impl PendingItem {
    pub fn new(config: &Config, row: &PendingConsumption) -> Self {
        PendingItem {
            id: row.id,
            student_id: row.student_id,
            student_name: row.student_name.clone(),
            lesson_id: row.lesson_id,
            lesson_start: config.local(row.lesson_start),
            lesson_title: row.lesson_title.clone(),
            created_at: config.local(row.created_at),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StudentDto {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub note: Option<String>,
    pub stream_url: Option<String>,
    /// Ссылка на доску ученика; null, если не задана.
    pub board_url: Option<String>,
    /// Логин входа по паролю; `null` — ученик только через Telegram.
    pub login: Option<String>,
    /// Цена занятия в целых рублях; `null` — не задана.
    pub price: Option<i64>,
    /// Длительность занятия в целых минутах; `null` — глобальная длительность.
    pub lesson_minutes: Option<i64>,
    /// Текущий счёт: последний неоплаченный, иначе последний вообще.
    pub payment: Option<PaymentSummary>,
}

impl StudentDto {
    pub async fn load(db: &Db, student: &Student) -> anyhow::Result<Self> {
        Ok(StudentDto {
            id: student.id,
            user_id: student.user_id,
            name: student.name.clone(),
            note: student.note.clone(),
            stream_url: db.stream_url(Who::Student(student.id)).await?,
            board_url: db.board_url(Who::Student(student.id)).await?,
            login: db.login_by_user_id(student.user_id).await?,
            price: student.price,
            lesson_minutes: student.lesson_minutes,
            payment: db
                .current_payment(student.id)
                .await?
                .as_ref()
                .map(PaymentSummary::from),
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct GroupDto {
    pub id: i64,
    pub name: String,
    /// Длительность занятия в целых минутах; `null` — глобальная длительность.
    pub lesson_minutes: Option<i64>,
    pub stream_url: Option<String>,
    /// Ссылка на доску группы; null, если не задана.
    pub board_url: Option<String>,
    pub member_ids: Vec<i64>,
}

impl GroupDto {
    pub async fn load(db: &Db, group: &Group) -> anyhow::Result<Self> {
        Ok(GroupDto {
            id: group.id,
            name: group.name.clone(),
            lesson_minutes: group.lesson_minutes,
            stream_url: db.stream_url(Who::Group(group.id)).await?,
            board_url: db.board_url(Who::Group(group.id)).await?,
            member_ids: db.group_member_ids(group.id).await?,
        })
    }
}

/// `{"kind": "student" | "group", "id": 5}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum WhoDto {
    Student { id: i64 },
    Group { id: i64 },
}

impl From<WhoDto> for Who {
    fn from(who: WhoDto) -> Self {
        match who {
            WhoDto::Student { id } => Who::Student(id),
            WhoDto::Group { id } => Who::Group(id),
        }
    }
}

impl From<Who> for WhoDto {
    fn from(who: Who) -> Self {
        match who {
            Who::Student(id) => WhoDto::Student { id },
            Who::Group(id) => WhoDto::Group { id },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::PaymentPatch;
    use crate::web::testing::{self, iso};
    use chrono::TimeDelta;
    use serde_json::json;

    fn fmt(config: &Config, at: chrono::DateTime<chrono::Utc>) -> String {
        config.local(at).format("%Y-%m-%dT%H:%M:%S").to_string()
    }

    #[tokio::test]
    async fn viewer_zone_loads_stored_or_falls_back() {
        let app = testing::app("dto-viewer-tz").await;
        let student = testing::student(&app.state.db, 42, "Маша").await;
        let viewer_id = ViewerId::Student(student.id);

        // A missing role record falls back to the passed zone.
        let viewer = ViewerTz::load(&app.state.db, chrono_tz::UTC, ViewerId::Student(999))
            .await
            .unwrap();
        assert_eq!(
            viewer,
            ViewerTz {
                tz: chrono_tz::UTC,
                stored: false,
            }
        );

        // A stored valid zone wins.
        app.state
            .db
            .set_user_timezone(42, "Asia/Vladivostok")
            .await
            .unwrap();
        let viewer = ViewerTz::load(&app.state.db, chrono_tz::UTC, viewer_id)
            .await
            .unwrap();
        assert_eq!(
            viewer,
            ViewerTz {
                tz: chrono_tz::Asia::Vladivostok,
                stored: true,
            }
        );

        // An unparseable stored value falls back instead of failing.
        app.state
            .db
            .set_user_timezone(42, "Марс")
            .await
            .unwrap();
        let viewer = ViewerTz::load(&app.state.db, chrono_tz::Europe::Moscow, viewer_id)
            .await
            .unwrap();
        assert_eq!(
            viewer,
            ViewerTz {
                tz: chrono_tz::Europe::Moscow,
                stored: false,
            }
        );

        let at = "2026-11-03T17:00:00Z".parse::<DateTime<Utc>>().unwrap();
        assert_eq!(
            local(chrono_tz::Asia::Vladivostok, at)
                .format("%Y-%m-%dT%H:%M:%S")
                .to_string(),
            "2026-11-04T03:00:00"
        );
        assert_eq!(
            local(chrono_tz::UTC, at)
                .format("%Y-%m-%dT%H:%M:%S")
                .to_string(),
            "2026-11-03T17:00:00"
        );
    }

    #[test]
    fn lesson_dto_shape() {
        let config = testing::config();
        let start = (config.now() + TimeDelta::days(2))
            .date_naive()
            .and_hms_opt(10, 0, 0)
            .unwrap()
            .and_utc();
        let lesson = LessonDetails {
            id: 7,
            starts_at: start,
            ends_at: start + TimeDelta::hours(1),
            series_id: Some(7),
            status: LessonStatus::Active,
            student_id: Some(3),
            group_id: None,
            title: "Иван".into(),
            stream_url: Some("https://meet.example/x".into()),
            board_url: Some("https://board.example/x".into()),
            attendance: None,
            homework_due: None,
        };
        let value = serde_json::to_value(LessonDto::new(
            &config,
            &lesson,
            2,
            0,
            0,
            0,
            LessonPaid::NoInvoices,
            false,
        ))
        .unwrap();
        assert_eq!(
            value,
            json!({
                "id": 7,
                "start": fmt(&config, start),
                "end": fmt(&config, start + TimeDelta::hours(1)),
                "title": "Иван",
                "series_id": 7,
                "status": "active",
                "student_id": 3,
                "group_id": null,
                "stream_url": "https://meet.example/x",
                "board_url": "https://board.example/x",
                "attendance": null,
                "materials": 2,
                "homework": 0,
                "homework_due": null,
                "homework_submitted": false,
                "works": 0,
                "tests": 0,
                "payment_status": "no_invoices",
                "locked": null,
            })
        );

        let cancelled = LessonDetails {
            status: LessonStatus::Cancelled,
            ..lesson.clone()
        };
        let value = serde_json::to_value(LessonDto::new(
            &config,
            &cancelled,
            0,
            0,
            0,
            0,
            LessonPaid::NoInvoices,
            false,
        ))
        .unwrap();
        assert_eq!(value["status"], "cancelled");
        assert_eq!(value["locked"], "Урок отменён");

        let marked = LessonDetails { attendance: Some(Attendance::Absent), ..lesson.clone() };
        let value = serde_json::to_value(LessonDto::new(
            &config,
            &marked,
            0,
            0,
            0,
            0,
            LessonPaid::NoInvoices,
            false,
        ))
        .unwrap();
        assert_eq!(value["attendance"], "absent");
        let attended = LessonDetails { attendance: Some(Attendance::Attended), ..lesson.clone() };
        let value = serde_json::to_value(LessonDto::new(
            &config,
            &attended,
            0,
            0,
            0,
            0,
            LessonPaid::NoInvoices,
            false,
        ))
        .unwrap();
        assert_eq!(value["attendance"], "attended");

        // Срок виден в местном поясе тем же форматом, что и start; флаг сдачи проброшен.
        let due = start + TimeDelta::days(1);
        let with_due = LessonDetails { homework_due: Some(due), ..lesson.clone() };
        let value = serde_json::to_value(LessonDto::new(
            &config,
            &with_due,
            0,
            0,
            0,
            0,
            LessonPaid::NoInvoices,
            true,
        ))
        .unwrap();
        assert_eq!(value["homework_due"], fmt(&config, due));
        assert_eq!(value["homework_submitted"], true);

        let past = LessonDetails {
            starts_at: start - TimeDelta::days(5),
            ends_at: start - TimeDelta::days(5) + TimeDelta::hours(1),
            ..lesson
        };
        let value = serde_json::to_value(LessonDto::new(
            &config,
            &past,
            0,
            0,
            0,
            0,
            LessonPaid::NoInvoices,
            false,
        ))
        .unwrap();
        assert_eq!(value["locked"], "Урок уже прошёл");
    }

    #[test]
    fn viewer_zone_shifts_lesson_times() {
        let config = testing::config();
        let start = "2026-11-03T17:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let lesson = LessonDetails {
            id: 7,
            starts_at: start,
            ends_at: start + TimeDelta::hours(1),
            series_id: None,
            status: LessonStatus::Active,
            student_id: Some(3),
            group_id: None,
            title: "Иван".into(),
            stream_url: None,
            board_url: None,
            attendance: None,
            // One day after the start: 17:00Z on 4 Nov is 03:00 on 5 Nov in Vladivostok.
            homework_due: Some(start + TimeDelta::days(1)),
        };
        let tutor = LessonDto::new(&config, &lesson, 2, 0, 0, 0, LessonPaid::NoInvoices, false);
        assert_eq!(iso(tutor.start), "2026-11-03T17:00:00");
        assert_eq!(iso(tutor.end), "2026-11-03T18:00:00");

        let viewer = LessonDto::new_in(
            chrono_tz::Asia::Vladivostok,
            &config,
            &lesson,
            2,
            0,
            0,
            0,
            LessonPaid::NoInvoices,
            false,
        );
        assert_eq!(iso(viewer.start), "2026-11-04T03:00:00");
        assert_eq!(iso(viewer.end), "2026-11-04T04:00:00");
        assert_eq!(
            viewer.homework_due.map(iso),
            Some("2026-11-05T03:00:00".into())
        );
        // Only the instants move; every other field is the tutor-zone value.
        assert_eq!(viewer.status, tutor.status);
        assert_eq!(viewer.homework_submitted, tutor.homework_submitted);
        assert_eq!(viewer.locked, tutor.locked);
        assert_eq!(viewer.payment_status, tutor.payment_status);
    }

    #[tokio::test]
    async fn viewer_zone_shifts_payment_times() {
        let app = testing::app("dto-viewer-pay").await;
        let db = &app.state.db;
        let config = testing::config();
        let student = testing::student(db, 42, "Маша").await;
        let at = "2026-11-03T17:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let due = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let payment = db
            .add_payment(student.id, None, None, 4, 6000, due, at)
            .await
            .unwrap();

        let tutor = PaymentDto::load(&config, db, &payment).await.unwrap();
        assert_eq!(iso(tutor.created_at), "2026-11-03T17:00:00");
        assert_eq!(tutor.due, due);
        let viewer = PaymentDto::load_in(chrono_tz::Asia::Vladivostok, db, &payment)
            .await
            .unwrap();
        assert_eq!(iso(viewer.created_at), "2026-11-04T03:00:00");
        assert_eq!(viewer.due, due);

        let paid = db
            .update_payment(
                payment.id,
                &PaymentPatch {
                    paid: Some(true),
                    ..Default::default()
                },
                at + TimeDelta::hours(1),
            )
            .await
            .unwrap()
            .unwrap();
        let tutor = PaymentDto::load(&config, db, &paid).await.unwrap();
        assert_eq!(tutor.paid_at.map(iso), Some("2026-11-03T18:00:00".into()));
        let viewer = PaymentDto::load_in(chrono_tz::Asia::Vladivostok, db, &paid)
            .await
            .unwrap();
        assert_eq!(viewer.paid_at.map(iso), Some("2026-11-04T04:00:00".into()));
        assert_eq!(viewer.due, due);
    }

    #[tokio::test]
    async fn lesson_dto_load_submission() {
        let app = testing::app("dto-lesson-load").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = testing::student(&state.db, 42, "Иван").await;
        let id = testing::book(state, Who::Student(ivan.id), testing::tomorrow(config, 10)).await;
        let due = testing::tomorrow(config, 18).and_utc();
        state.db.set_homework_due(id, Some(due)).await.unwrap();
        let lesson = state.db.lesson(id).await.unwrap().unwrap();

        // Без ученика (репетитор): срок местный, флаг false.
        let dto = LessonDto::load(config, &state.db, &lesson, None).await.unwrap();
        assert_eq!(dto.homework_due, Some(config.local(due)));
        assert!(!dto.homework_submitted);

        // Ученик ещё не сдавал.
        let dto = LessonDto::load(config, &state.db, &lesson, Some(&ivan)).await.unwrap();
        assert!(!dto.homework_submitted);

        // «Готово» поднимает флаг; очистка сдачи опускает.
        state.db.mark_submitted(id, ivan.id, crate::service::now_utc(config)).await.unwrap();
        let dto = LessonDto::load(config, &state.db, &lesson, Some(&ivan)).await.unwrap();
        assert!(dto.homework_submitted);
        state.db.clear_submission(id, ivan.id).await.unwrap();
        let dto = LessonDto::load(config, &state.db, &lesson, Some(&ivan)).await.unwrap();
        assert!(!dto.homework_submitted);
    }

    #[test]
    fn who_dto_json() {
        let who: WhoDto = serde_json::from_value(json!({"kind": "group", "id": 5})).unwrap();
        assert_eq!(who, WhoDto::Group { id: 5 });
        assert_eq!(Who::from(who), Who::Group(5));
        assert_eq!(
            serde_json::to_value(WhoDto::from(Who::Student(3))).unwrap(),
            json!({"kind": "student", "id": 3})
        );
        assert!(serde_json::from_value::<WhoDto>(json!({"kind": "teacher", "id": 1})).is_err());
        assert!(serde_json::from_value::<WhoDto>(json!({"id": 1})).is_err());
    }

    #[tokio::test]
    async fn people_dto_shape() {
        let app = testing::app("dto-people").await;
        let db = &app.state.db;
        let student = testing::student(db, 5, "Иван").await;
        db.set_stream_url(Who::Student(student.id), Some("https://zoom.us/j/1"))
            .await
            .unwrap();
        db.set_board_url(Who::Student(student.id), Some("https://board.example/x"))
            .await
            .unwrap();
        let group = db.upsert_group("Python").await.unwrap();
        db.toggle_member(group.id, student.id).await.unwrap();

        let value = serde_json::to_value(StudentDto::load(db, &student).await.unwrap()).unwrap();
        assert_eq!(
            value,
            json!({"id": student.id, "user_id": 5, "name": "Иван", "note": null,
                "stream_url": "https://zoom.us/j/1", "board_url": "https://board.example/x",
                "login": null,
                "price": null, "lesson_minutes": null, "payment": null})
        );
        let value = serde_json::to_value(GroupDto::load(db, &group).await.unwrap()).unwrap();
        assert_eq!(
            value,
            json!({"id": group.id, "name": "Python", "lesson_minutes": null,
                "stream_url": null, "board_url": null, "member_ids": [student.id]})
        );
        // Длительность группы видна в её DTO.
        db.set_group_lesson_minutes(group.id, Some(45)).await.unwrap();
        let group = db.group_by_id(group.id).await.unwrap().unwrap();
        let value = serde_json::to_value(GroupDto::load(db, &group).await.unwrap()).unwrap();
        assert_eq!(value["lesson_minutes"], 45);
        // Цена, длительность и текущий счёт видны в сводке ученика.
        db.set_student_price(student.id, Some(1500)).await.unwrap();
        db.set_student_lesson_minutes(student.id, Some(90)).await.unwrap();
        let student = db.student_by_id(student.id).await.unwrap().unwrap();
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let payment = db
            .add_payment(student.id, None, None, 4, 6000, due, chrono::Utc::now())
            .await
            .unwrap();
        let value = serde_json::to_value(StudentDto::load(db, &student).await.unwrap()).unwrap();
        assert_eq!(value["price"], 1500);
        assert_eq!(value["lesson_minutes"], 90);
        assert_eq!(
            value["payment"],
            json!({"id": payment.id, "lessons": 4, "amount": 6000,
                "due": "2026-12-15", "paid": false})
        );
        let web = db
            .create_web_student("Оля", None, "+7 999 111-22-33")
            .await
            .unwrap()
            .unwrap();
        let value =
            serde_json::to_value(StudentDto::load(db, &web.student).await.unwrap()).unwrap();
        assert_eq!(
            value,
            json!({"id": web.student.id, "user_id": -1, "name": "Оля", "note": null,
                "stream_url": null, "board_url": null, "login": "79991112233",
                "price": null, "lesson_minutes": null, "payment": null})
        );
    }
}
