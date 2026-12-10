-- Revoke sessions issued before a password credential was pinned to its
-- workspace.
--
-- A password credential used to issue a session in the workspace selected by
-- the user, so the session row already carried a tutor_id that did not have to
-- match the credential's issuing workspace. The old NULL-only cleanup missed
-- those bound sessions. Authentication provenance cannot be recovered now, so
-- every existing session of a web account with memberships in more than one
-- workspace is revoked. A single-workspace account keeps its sessions: no
-- other workspace could have issued them.
--
-- The migration runs once (sqlx records it). New sessions are issued only by
-- `create_tutor_session`, which checks the served workspace, so a legitimate
-- login after this step is not revoked on later restarts.
DELETE FROM sessions
WHERE user_id IN (SELECT user_id FROM web_accounts)
  AND user_id IN (
      SELECT user_id FROM (
          SELECT user_id, owner_id FROM students WHERE owner_id IS NOT NULL
          UNION
          SELECT user_id, owner_id FROM parents WHERE owner_id IS NOT NULL
      )
      GROUP BY user_id
      HAVING COUNT(DISTINCT owner_id) > 1
  );