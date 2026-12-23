CREATE TABLE IF NOT EXISTS "streaming_server_status" (
  "server_id" text PRIMARY KEY NOT NULL,
  "label" text DEFAULT '' NOT NULL,
  "type" text DEFAULT 'sub_dub' NOT NULL,
  "player_type" text DEFAULT 'mpv' NOT NULL,
  "status" text DEFAULT 'unknown' NOT NULL,
  "last_checked_at" timestamp with time zone,
  "last_ok_at" timestamp with time zone,
  "response_time_ms" integer,
  "fail_streak" integer DEFAULT 0 NOT NULL,
  "last_error" text,
  "last_anilist_id" integer,
  "last_language" text
);
--> statement-breakpoint
CREATE TABLE IF NOT EXISTS "streaming_server_check_history" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "server_id" text NOT NULL,
  "ok" boolean NOT NULL,
  "response_time_ms" integer,
  "error" text,
  "checked_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "streaming_server_checks_server_time_idx"
  ON "streaming_server_check_history" ("server_id", "checked_at");
