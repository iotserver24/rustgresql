CREATE TABLE IF NOT EXISTS "anime_notification_reads" (
  "user_id" uuid NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
  "anime_id" text NOT NULL,
  "episode_number" integer DEFAULT 0 NOT NULL,
  "read_at" timestamp with time zone DEFAULT now() NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS "anime_notification_reads_user_anime_idx"
  ON "anime_notification_reads" ("user_id", "anime_id");
CREATE INDEX IF NOT EXISTS "anime_notification_reads_user_idx"
  ON "anime_notification_reads" ("user_id");
