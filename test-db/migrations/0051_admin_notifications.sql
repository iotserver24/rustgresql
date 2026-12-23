CREATE TABLE IF NOT EXISTS "notification_broadcasts" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"topic" text NOT NULL,
	"type" text NOT NULL,
	"title" text NOT NULL,
	"body" text NOT NULL,
	"anime_id" text,
	"episode_number" integer,
	"action_url" text,
	"action_label" text,
	"media_type" text,
	"media_url" text,
	"image_url" text,
	"reference_id" text,
	"campaign" text,
	"priority" text DEFAULT 'normal' NOT NULL,
	"collapse_key" text,
	"status" text DEFAULT 'sent' NOT NULL,
	"error" text,
	"fcm_message_id" text,
	"sent_by" text,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "notification_broadcasts_created_idx" ON "notification_broadcasts" USING btree ("created_at");
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "notification_broadcasts_topic_idx" ON "notification_broadcasts" USING btree ("topic");
