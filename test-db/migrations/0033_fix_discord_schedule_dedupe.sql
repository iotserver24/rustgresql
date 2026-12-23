UPDATE "discord_release_posts"
SET "anime_id" = CASE
  WHEN "anilist_id" IS NOT NULL AND "anilist_id" <> '' THEN 'anilist:' || "anilist_id"
  WHEN "mal_id" IS NOT NULL AND "mal_id" <> '' THEN 'mal:' || "mal_id"
  ELSE "anime_id"
END
WHERE "channel_id" = 'schedule-webhook';

WITH ranked AS (
  SELECT
    "id",
    row_number() OVER (
      PARTITION BY "anime_id", "episode_number", "channel_id"
      ORDER BY "posted_at" DESC, "id" DESC
    ) AS rn
  FROM "discord_release_posts"
)
DELETE FROM "discord_release_posts"
WHERE "id" IN (SELECT "id" FROM ranked WHERE rn > 1);

DROP INDEX IF EXISTS "discord_release_posts_event_channel_idx";

CREATE UNIQUE INDEX IF NOT EXISTS "discord_release_posts_event_channel_idx"
  ON "discord_release_posts" ("anime_id", "episode_number", "channel_id");
