ALTER TABLE "continue_watching_entries" ADD COLUMN IF NOT EXISTS "anilist_id" text;--> statement-breakpoint
ALTER TABLE "continue_watching_entries" ADD COLUMN IF NOT EXISTS "mal_id" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "lunar_user_id" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "lunar_access_token" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "lunar_refresh_token" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "lunar_expires_at" bigint;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "lunar_username" text;--> statement-breakpoint
ALTER TABLE "watchlist_entries" ADD COLUMN IF NOT EXISTS "anilist_id" text;--> statement-breakpoint
ALTER TABLE "watchlist_entries" ADD COLUMN IF NOT EXISTS "mal_id" text;