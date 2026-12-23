-- Net-new from schema (0040–0044 already cover reactions, sessions, TOTP, replies, debug_sessions).
-- Must use IF NOT EXISTS: this file may re-run after the journal `when` fix, and prior
-- migrations already created the overlapping objects on production DBs.
CREATE TABLE IF NOT EXISTS "chat_moderation" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"room_slug" text NOT NULL,
	"user_id" uuid NOT NULL,
	"username" text NOT NULL,
	"type" text NOT NULL,
	"reason" text DEFAULT '' NOT NULL,
	"until" timestamp with time zone,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
ALTER TABLE "chat_rooms" ADD COLUMN IF NOT EXISTS "slowmode_seconds" integer DEFAULT 5 NOT NULL;
--> statement-breakpoint
ALTER TABLE "chat_rooms" ADD COLUMN IF NOT EXISTS "announcement" text;
--> statement-breakpoint
CREATE UNIQUE INDEX IF NOT EXISTS "chat_moderation_room_user_idx" ON "chat_moderation" USING btree ("room_slug","user_id");
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "chat_moderation_room_idx" ON "chat_moderation" USING btree ("room_slug");
