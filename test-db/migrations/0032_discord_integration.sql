ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "discord_user_id" text;
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "discord_username" text;
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "discord_global_name" text;
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "discord_avatar" text;
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "discord_access_token" text;
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "discord_refresh_token" text;
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "discord_token_expires_at" timestamp with time zone;
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "discord_connected_at" timestamp with time zone;
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "discord_roles_synced_at" timestamp with time zone;
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "discord_sync_nickname" boolean DEFAULT false NOT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS "users_discord_user_id_idx" ON "users" ("discord_user_id") WHERE "discord_user_id" IS NOT NULL;

CREATE TABLE IF NOT EXISTS "discord_release_posts" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "anime_id" text NOT NULL,
  "anilist_id" text,
  "mal_id" text,
  "episode_number" integer NOT NULL,
  "scheduled_at" timestamp with time zone NOT NULL,
  "title" text,
  "channel_id" text NOT NULL,
  "message_id" text NOT NULL,
  "posted_at" timestamp with time zone DEFAULT now() NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS "discord_release_posts_event_channel_idx"
  ON "discord_release_posts" ("anime_id", "episode_number", "channel_id");

CREATE TABLE IF NOT EXISTS "discord_chat_mirrors" (
  "chat_message_id" uuid PRIMARY KEY REFERENCES "chat_messages"("id") ON DELETE cascade,
  "discord_channel_id" text NOT NULL,
  "discord_message_id" text NOT NULL,
  "source" text NOT NULL DEFAULT 'anisurge',
  "created_at" timestamp with time zone DEFAULT now() NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS "discord_chat_mirrors_discord_message_idx"
  ON "discord_chat_mirrors" ("discord_channel_id", "discord_message_id");
