ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "anilist_id" text;
ALTER TABLE "users" ADD COLUMN IF NOT EXISTS "mal_id" text;
ALTER TABLE "watchlist_entries" ADD COLUMN IF NOT EXISTS "anilist_id" text;
ALTER TABLE "watchlist_entries" ADD COLUMN IF NOT EXISTS "mal_id" text;
ALTER TABLE "continue_watching_entries" ADD COLUMN IF NOT EXISTS "anilist_id" text;
ALTER TABLE "continue_watching_entries" ADD COLUMN IF NOT EXISTS "mal_id" text;
