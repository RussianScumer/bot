-- Pin a password credential to the workspace that issued it.
--
-- A tutor-created web account used to log in through the user's selected
-- workspace, so a password issued by tutor A opened tutor B as soon as the
-- user joined B. The credential now carries its issuing workspace; password
-- login and password changes use that workspace only. A NULL credential is a
-- legacy row that cannot be attributed: login fails closed until a reset from
-- its unique owning workspace pins it, and the backfill below pins only rows
-- whose owner is unambiguous.
--
-- The column is additive and nullable: old rows stay readable until the
-- backfill resolves them. A legacy password was only ever created together
-- with a student or parent row in the issuing workspace, and deactivation
-- keeps that row; so a user with rows in exactly one workspace can only have
-- received the password there. A one-workspace database pins every remaining
-- row to its sole tutor. Ambiguous rows stay NULL and are handled fail-closed
-- by the application.
ALTER TABLE web_accounts ADD COLUMN tutor_id INTEGER REFERENCES tutors (id);

UPDATE web_accounts
SET tutor_id = (
    SELECT owner_id FROM (
        SELECT owner_id FROM students
        WHERE user_id = web_accounts.user_id AND owner_id IS NOT NULL
        UNION
        SELECT owner_id FROM parents
        WHERE user_id = web_accounts.user_id AND owner_id IS NOT NULL
    )
    ORDER BY owner_id
    LIMIT 1
)
WHERE tutor_id IS NULL
  AND (
      SELECT COUNT(DISTINCT owner_id) FROM (
          SELECT owner_id FROM students
          WHERE user_id = web_accounts.user_id AND owner_id IS NOT NULL
          UNION
          SELECT owner_id FROM parents
          WHERE user_id = web_accounts.user_id AND owner_id IS NOT NULL
      )
  ) = 1;

UPDATE web_accounts
SET tutor_id = (SELECT id FROM tutors ORDER BY id LIMIT 1)
WHERE tutor_id IS NULL
  AND (SELECT COUNT(*) FROM tutors) = 1;