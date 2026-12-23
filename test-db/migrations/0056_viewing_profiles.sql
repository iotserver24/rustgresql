ALTER TABLE "users" ADD COLUMN "family_enabled" boolean DEFAULT false NOT NULL;
--> statement-breakpoint
CREATE TABLE "viewing_profiles" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "user_id" uuid NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
  "name" text NOT NULL,
  "is_primary" boolean DEFAULT false NOT NULL,
  "is_child" boolean DEFAULT true NOT NULL,
  "avatar_url" text,
  "pin_hash" text,
  "max_age_rating" integer,
  "block_unrated" boolean DEFAULT true NOT NULL,
  "settings" jsonb DEFAULT '{}'::jsonb NOT NULL,
  "access_version" integer DEFAULT 0 NOT NULL,
  "created_at" timestamptz DEFAULT now() NOT NULL,
  "updated_at" timestamptz DEFAULT now() NOT NULL,
  CONSTRAINT "viewing_profiles_rating_check" CHECK ("max_age_rating" IS NULL OR "max_age_rating" IN (0, 13, 16, 18)),
  CONSTRAINT "viewing_profiles_primary_check" CHECK (NOT "is_primary" OR NOT "is_child"),
  CONSTRAINT "viewing_profiles_child_rating_check" CHECK (NOT "is_child" OR "max_age_rating" IS NOT NULL)
);
--> statement-breakpoint
CREATE UNIQUE INDEX "viewing_profiles_primary_idx" ON "viewing_profiles" ("user_id") WHERE "is_primary" = true;
--> statement-breakpoint
CREATE UNIQUE INDEX "viewing_profiles_user_id_idx" ON "viewing_profiles" ("user_id", "id");
--> statement-breakpoint
CREATE TABLE "viewing_pin_attempts" (
  "user_id" uuid PRIMARY KEY NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
  "attempts" integer DEFAULT 0 NOT NULL,
  "window_started_at" timestamptz DEFAULT now() NOT NULL
);
--> statement-breakpoint
-- Preserve every legacy watchlist/history row: primary libraries keep profile_id NULL.
INSERT INTO "viewing_profiles" ("user_id", "name", "is_primary", "is_child", "avatar_url", "block_unrated")
SELECT "id", left(coalesce(nullif(trim("username"), ''), 'Primary'), 32), true, false,
       coalesce("custom_pfp_url", "avatar_url"), false
FROM "users" ON CONFLICT DO NOTHING;
--> statement-breakpoint
-- New accounts created by any existing account/bot/import path also get a primary.
CREATE FUNCTION "create_primary_viewing_profile"() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  INSERT INTO "viewing_profiles" ("user_id", "name", "is_primary", "is_child", "avatar_url", "block_unrated")
  VALUES (NEW."id", left(coalesce(nullif(trim(NEW."username"), ''), 'Primary'), 32), true, false,
          coalesce(NEW."custom_pfp_url", NEW."avatar_url"), false);
  RETURN NEW;
END;
$$;
--> statement-breakpoint
CREATE TRIGGER "users_create_primary_viewing_profile" AFTER INSERT ON "users"
FOR EACH ROW EXECUTE FUNCTION "create_primary_viewing_profile"();
--> statement-breakpoint
ALTER TABLE "user_sessions" ADD COLUMN "viewing_profile_id" uuid;
--> statement-breakpoint
ALTER TABLE "user_sessions" ADD COLUMN "viewing_profile_locked" boolean DEFAULT false NOT NULL;
--> statement-breakpoint
ALTER TABLE "user_sessions" ADD COLUMN "viewing_access_version" integer DEFAULT 0 NOT NULL;
--> statement-breakpoint
UPDATE "user_sessions" s SET "viewing_profile_id" = p."id"
FROM "viewing_profiles" p WHERE p."user_id" = s."user_id" AND p."is_primary";
--> statement-breakpoint
ALTER TABLE "user_sessions" ADD CONSTRAINT "user_sessions_owned_viewing_profile_fk"
FOREIGN KEY ("user_id", "viewing_profile_id") REFERENCES "viewing_profiles" ("user_id", "id");
--> statement-breakpoint
CREATE INDEX "user_sessions_viewing_profile_idx" ON "user_sessions" ("viewing_profile_id");
--> statement-breakpoint
ALTER TABLE "watchlist_entries" ADD COLUMN "profile_id" uuid;
--> statement-breakpoint
ALTER TABLE "continue_watching_entries" ADD COLUMN "profile_id" uuid;
--> statement-breakpoint
ALTER TABLE "watchlist_entries" ADD CONSTRAINT "watchlist_entries_owned_profile_fk"
FOREIGN KEY ("user_id", "profile_id") REFERENCES "viewing_profiles" ("user_id", "id") ON DELETE CASCADE;
--> statement-breakpoint
ALTER TABLE "continue_watching_entries" ADD CONSTRAINT "continue_watching_owned_profile_fk"
FOREIGN KEY ("user_id", "profile_id") REFERENCES "viewing_profiles" ("user_id", "id") ON DELETE CASCADE;
--> statement-breakpoint
DROP INDEX "watchlist_entries_user_anime_idx";
--> statement-breakpoint
CREATE UNIQUE INDEX "watchlist_entries_user_anime_idx" ON "watchlist_entries" ("user_id", "anime_id") WHERE "profile_id" IS NULL;
--> statement-breakpoint
CREATE UNIQUE INDEX "watchlist_entries_profile_anime_idx" ON "watchlist_entries" ("user_id", "profile_id", "anime_id") WHERE "profile_id" IS NOT NULL;
--> statement-breakpoint
DROP INDEX "continue_watching_user_anime_ep_idx";
--> statement-breakpoint
CREATE UNIQUE INDEX "continue_watching_user_anime_ep_idx" ON "continue_watching_entries" ("user_id", "anime_id", "episode_id") WHERE "profile_id" IS NULL;
--> statement-breakpoint
CREATE UNIQUE INDEX "continue_watching_profile_anime_ep_idx" ON "continue_watching_entries" ("user_id", "profile_id", "anime_id", "episode_id") WHERE "profile_id" IS NOT NULL;
--> statement-breakpoint
DROP INDEX "watchlist_entries_user_folder_idx";
--> statement-breakpoint
CREATE INDEX "watchlist_entries_user_folder_idx" ON "watchlist_entries" ("user_id", "profile_id", "folder");
--> statement-breakpoint
DROP INDEX "continue_watching_user_updated_idx";
--> statement-breakpoint
CREATE INDEX "continue_watching_user_updated_idx" ON "continue_watching_entries" ("user_id", "profile_id", "last_updated" DESC);
