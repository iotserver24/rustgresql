CREATE TABLE IF NOT EXISTS "discord_log_events" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "type" text NOT NULL,
  "discord_user_id" text NOT NULL,
  "discord_username" text,
  "anisurge_username" text,
  "premium" boolean DEFAULT false NOT NULL,
  "timestamp" timestamp with time zone NOT NULL,
  "created_at" timestamp with time zone DEFAULT now() NOT NULL
);
