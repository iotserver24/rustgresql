ALTER TABLE "users" ADD COLUMN "display_name" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "bio" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "website" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "timezone" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "join_date" timestamp with time zone;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "role" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "email_verified" boolean;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "is_private" boolean;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "show_online_status" boolean;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "reanime_settings" jsonb DEFAULT '{}'::jsonb NOT NULL;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "discord_token" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "anilist_access_token" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "anilist_expires_at" bigint;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "anilist_username" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "mal_access_token" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "mal_refresh_token" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "mal_expires_at" bigint;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "mal_username" text;