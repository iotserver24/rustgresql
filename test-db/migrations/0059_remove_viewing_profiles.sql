-- Removes the viewing-profiles / family feature (inverts 0056, and the parts of
-- 0057/0058 that were profile-built). Collections and discovery preferences are
-- dropped entirely. Viewing events, device heartbeats and playback handoffs
-- survive, re-keyed to the account (user + device session) instead of profiles.
-- Child-profile library rows are deleted; account (profile_id NULL) rows stay.

DROP TRIGGER IF EXISTS "users_create_primary_viewing_profile" ON "users";
--> statement-breakpoint
DROP FUNCTION IF EXISTS "create_primary_viewing_profile"();
--> statement-breakpoint
DROP TABLE IF EXISTS "viewing_collections";
--> statement-breakpoint
DROP TABLE IF EXISTS "viewing_discovery_preferences";
--> statement-breakpoint
DROP TABLE IF EXISTS "playback_handoffs";
--> statement-breakpoint
DROP TABLE IF EXISTS "viewing_device_heartbeats";
--> statement-breakpoint
-- Keep measured watch history: re-key viewing_events from profile to account.
DROP INDEX IF EXISTS "viewing_events_event_idx";
--> statement-breakpoint
DROP INDEX IF EXISTS "viewing_events_sequence_idx";
--> statement-breakpoint
DROP INDEX IF EXISTS "viewing_events_scope_time_idx";
--> statement-breakpoint
DROP INDEX IF EXISTS "viewing_events_coverage_idx";
--> statement-breakpoint
ALTER TABLE "viewing_events" DROP CONSTRAINT IF EXISTS "viewing_events_owned_profile_fk";
--> statement-breakpoint
ALTER TABLE "viewing_events" DROP COLUMN IF EXISTS "profile_id";
--> statement-breakpoint
CREATE UNIQUE INDEX "viewing_events_event_idx" ON "viewing_events" ("user_id", "session_id", "event_id");
--> statement-breakpoint
CREATE UNIQUE INDEX "viewing_events_sequence_idx" ON "viewing_events" ("user_id", "session_id", "playback_session_id", "sequence");
--> statement-breakpoint
CREATE INDEX "viewing_events_scope_time_idx" ON "viewing_events" ("user_id", "occurred_at");
--> statement-breakpoint
CREATE INDEX "viewing_events_coverage_idx" ON "viewing_events" ("user_id", "started_at");
--> statement-breakpoint
-- Device-to-device handoff, now account-level: any two live sessions of one user.
CREATE TABLE "viewing_device_heartbeats" (
  "session_id" uuid PRIMARY KEY NOT NULL,
  "user_id" uuid NOT NULL,
  "last_seen_at" timestamptz NOT NULL,
  CONSTRAINT "viewing_device_heartbeats_session_id_user_sessions_id_fk" FOREIGN KEY ("session_id") REFERENCES "user_sessions" ("id") ON DELETE CASCADE,
  CONSTRAINT "viewing_device_heartbeats_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "users" ("id") ON DELETE CASCADE
);
--> statement-breakpoint
CREATE INDEX "viewing_device_heartbeats_user_idx" ON "viewing_device_heartbeats" ("user_id");
--> statement-breakpoint
CREATE TABLE "playback_handoffs" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "user_id" uuid NOT NULL,
  "source_session_id" uuid NOT NULL,
  "target_session_id" uuid NOT NULL,
  "request_id" text NOT NULL,
  "request_hash" text NOT NULL,
  "anime_id" text NOT NULL,
  "episode_id" text NOT NULL,
  "current_time" double precision NOT NULL,
  "duration" double precision NOT NULL,
  "title" text NOT NULL,
  "server" text,
  "language" text,
  "status" text DEFAULT 'pending' NOT NULL,
  "created_at" timestamptz DEFAULT now() NOT NULL,
  "expires_at" timestamptz NOT NULL,
  "responded_at" timestamptz,
  CONSTRAINT "playback_handoffs_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "users" ("id") ON DELETE CASCADE,
  CONSTRAINT "playback_handoffs_source_session_id_user_sessions_id_fk" FOREIGN KEY ("source_session_id") REFERENCES "user_sessions" ("id") ON DELETE CASCADE,
  CONSTRAINT "playback_handoffs_target_session_id_user_sessions_id_fk" FOREIGN KEY ("target_session_id") REFERENCES "user_sessions" ("id") ON DELETE CASCADE,
  CONSTRAINT "playback_handoffs_target_check" CHECK ("source_session_id" <> "target_session_id"),
  CONSTRAINT "playback_handoffs_time_check" CHECK ("current_time" >= 0 AND "current_time" <= "duration" AND "duration" > 0 AND "duration" <= 86400),
  CONSTRAINT "playback_handoffs_ttl_check" CHECK ("expires_at" > "created_at" AND "expires_at" <= "created_at" + interval '5 minutes'),
  CONSTRAINT "playback_handoffs_status_check" CHECK (("status" = 'pending' AND "responded_at" IS NULL) OR ("status" IN ('accepted', 'declined') AND "responded_at" IS NOT NULL)),
  CONSTRAINT "playback_handoffs_request_check" CHECK ("request_id" ~ '^[A-Za-z0-9_-]{8,100}$' AND "request_hash" ~ '^[0-9a-f]{64}$')
);
--> statement-breakpoint
CREATE UNIQUE INDEX "playback_handoffs_source_request_idx" ON "playback_handoffs" ("source_session_id", "request_id");
--> statement-breakpoint
CREATE INDEX "playback_handoffs_inbox_idx" ON "playback_handoffs" ("user_id", "target_session_id", "expires_at");
--> statement-breakpoint
CREATE INDEX "playback_handoffs_created_idx" ON "playback_handoffs" ("user_id", "created_at");
--> statement-breakpoint
-- Library tables return to their pre-profile shape; child rows are removed first.
DELETE FROM "watchlist_entries" WHERE "profile_id" IS NOT NULL;
--> statement-breakpoint
ALTER TABLE "watchlist_entries" DROP CONSTRAINT IF EXISTS "watchlist_entries_owned_profile_fk";
--> statement-breakpoint
DROP INDEX IF EXISTS "watchlist_entries_user_anime_idx";
--> statement-breakpoint
DROP INDEX IF EXISTS "watchlist_entries_profile_anime_idx";
--> statement-breakpoint
DROP INDEX IF EXISTS "watchlist_entries_user_folder_idx";
--> statement-breakpoint
ALTER TABLE "watchlist_entries" DROP COLUMN IF EXISTS "profile_id";
--> statement-breakpoint
CREATE UNIQUE INDEX "watchlist_entries_user_anime_idx" ON "watchlist_entries" ("user_id", "anime_id");
--> statement-breakpoint
CREATE INDEX "watchlist_entries_user_folder_idx" ON "watchlist_entries" ("user_id", "folder");
--> statement-breakpoint
DELETE FROM "continue_watching_entries" WHERE "profile_id" IS NOT NULL;
--> statement-breakpoint
ALTER TABLE "continue_watching_entries" DROP CONSTRAINT IF EXISTS "continue_watching_owned_profile_fk";
--> statement-breakpoint
DROP INDEX IF EXISTS "continue_watching_user_anime_ep_idx";
--> statement-breakpoint
DROP INDEX IF EXISTS "continue_watching_profile_anime_ep_idx";
--> statement-breakpoint
DROP INDEX IF EXISTS "continue_watching_user_updated_idx";
--> statement-breakpoint
ALTER TABLE "continue_watching_entries" DROP COLUMN IF EXISTS "profile_id";
--> statement-breakpoint
CREATE UNIQUE INDEX "continue_watching_user_anime_ep_idx" ON "continue_watching_entries" ("user_id", "anime_id", "episode_id");
--> statement-breakpoint
CREATE INDEX "continue_watching_user_updated_idx" ON "continue_watching_entries" ("user_id", "last_updated" DESC);
--> statement-breakpoint
ALTER TABLE "user_sessions" DROP CONSTRAINT IF EXISTS "user_sessions_owned_viewing_profile_fk";
--> statement-breakpoint
DROP INDEX IF EXISTS "user_sessions_viewing_profile_idx";
--> statement-breakpoint
ALTER TABLE "user_sessions" DROP COLUMN IF EXISTS "viewing_profile_id";
--> statement-breakpoint
ALTER TABLE "user_sessions" DROP COLUMN IF EXISTS "viewing_profile_locked";
--> statement-breakpoint
ALTER TABLE "user_sessions" DROP COLUMN IF EXISTS "viewing_access_version";
--> statement-breakpoint
DROP TABLE IF EXISTS "viewing_pin_attempts";
--> statement-breakpoint
DROP TABLE IF EXISTS "viewing_profiles";
--> statement-breakpoint
ALTER TABLE "users" DROP COLUMN IF EXISTS "family_enabled";
