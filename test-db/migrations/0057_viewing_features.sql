-- Requires 0056_viewing_profiles. All feature rows use the real profile UUID,
-- including primary profiles; legacy library profile_id=NULL is never used here.
-- Creates empty feature tables only; no inferred or historical viewing events.
CREATE TABLE "viewing_collections" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "user_id" uuid NOT NULL,
  "profile_id" uuid NOT NULL,
  "name" text NOT NULL,
  "description" text DEFAULT '' NOT NULL,
  "cover_url" text,
  "tags" jsonb DEFAULT '[]'::jsonb NOT NULL,
  "items" jsonb DEFAULT '[]'::jsonb NOT NULL,
  "revision" integer DEFAULT 1 NOT NULL,
  "share_token" text,
  "created_at" timestamptz DEFAULT now() NOT NULL,
  "updated_at" timestamptz DEFAULT now() NOT NULL,
  CONSTRAINT "viewing_collections_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "users" ("id") ON DELETE CASCADE,
  CONSTRAINT "viewing_collections_owned_profile_fk" FOREIGN KEY ("user_id", "profile_id") REFERENCES "viewing_profiles" ("user_id", "id") ON DELETE CASCADE,
  CONSTRAINT "viewing_collections_revision_check" CHECK ("revision" >= 1),
  CONSTRAINT "viewing_collections_name_check" CHECK (char_length("name") BETWEEN 1 AND 80 AND char_length("description") <= 2000),
  CONSTRAINT "viewing_collections_tags_check" CHECK (jsonb_typeof("tags") = 'array' AND jsonb_array_length("tags") <= 20),
  CONSTRAINT "viewing_collections_items_check" CHECK (jsonb_typeof("items") = 'array' AND jsonb_array_length("items") <= 500),
  CONSTRAINT "viewing_collections_share_token_check" CHECK ("share_token" IS NULL OR "share_token" ~ '^[A-Za-z0-9_-]{43}$')
);
--> statement-breakpoint
CREATE INDEX "viewing_collections_scope_idx" ON "viewing_collections" ("user_id", "profile_id");
--> statement-breakpoint
CREATE UNIQUE INDEX "viewing_collections_share_token_idx" ON "viewing_collections" ("share_token");
--> statement-breakpoint
CREATE TABLE "viewing_discovery_preferences" (
  "profile_id" uuid PRIMARY KEY NOT NULL,
  "user_id" uuid NOT NULL,
  "hide_completed" boolean DEFAULT false NOT NULL,
  "not_interested_anime_ids" jsonb DEFAULT '[]'::jsonb NOT NULL,
  "updated_at" timestamptz DEFAULT now() NOT NULL,
  CONSTRAINT "viewing_discovery_preferences_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "users" ("id") ON DELETE CASCADE,
  CONSTRAINT "viewing_discovery_preferences_owned_profile_fk" FOREIGN KEY ("user_id", "profile_id") REFERENCES "viewing_profiles" ("user_id", "id") ON DELETE CASCADE,
  CONSTRAINT "viewing_discovery_preferences_ids_check" CHECK (jsonb_typeof("not_interested_anime_ids") = 'array' AND jsonb_array_length("not_interested_anime_ids") <= 500)
);
--> statement-breakpoint
CREATE TABLE "viewing_device_heartbeats" (
  "session_id" uuid PRIMARY KEY NOT NULL,
  "user_id" uuid NOT NULL,
  "profile_id" uuid NOT NULL,
  "access_version" integer NOT NULL,
  "last_seen_at" timestamptz NOT NULL,
  CONSTRAINT "viewing_device_heartbeats_session_id_user_sessions_id_fk" FOREIGN KEY ("session_id") REFERENCES "user_sessions" ("id") ON DELETE CASCADE,
  CONSTRAINT "viewing_device_heartbeats_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "users" ("id") ON DELETE CASCADE,
  CONSTRAINT "viewing_device_heartbeats_owned_profile_fk" FOREIGN KEY ("user_id", "profile_id") REFERENCES "viewing_profiles" ("user_id", "id") ON DELETE CASCADE,
  CONSTRAINT "viewing_device_heartbeats_access_check" CHECK ("access_version" >= 0)
);
--> statement-breakpoint
CREATE INDEX "viewing_device_heartbeats_scope_idx" ON "viewing_device_heartbeats" ("user_id", "profile_id");
--> statement-breakpoint
CREATE TABLE "playback_handoffs" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "user_id" uuid NOT NULL,
  "profile_id" uuid NOT NULL,
  "source_session_id" uuid NOT NULL,
  "target_session_id" uuid NOT NULL,
  "access_version" integer NOT NULL,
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
  CONSTRAINT "playback_handoffs_owned_profile_fk" FOREIGN KEY ("user_id", "profile_id") REFERENCES "viewing_profiles" ("user_id", "id") ON DELETE CASCADE,
  CONSTRAINT "playback_handoffs_access_check" CHECK ("access_version" >= 0),
  CONSTRAINT "playback_handoffs_target_check" CHECK ("source_session_id" <> "target_session_id"),
  CONSTRAINT "playback_handoffs_time_check" CHECK ("current_time" >= 0 AND "current_time" <= "duration" AND "duration" > 0 AND "duration" <= 86400),
  CONSTRAINT "playback_handoffs_ttl_check" CHECK ("expires_at" > "created_at" AND "expires_at" <= "created_at" + interval '5 minutes'),
  CONSTRAINT "playback_handoffs_status_check" CHECK (("status" = 'pending' AND "responded_at" IS NULL) OR ("status" IN ('accepted', 'declined') AND "responded_at" IS NOT NULL)),
  CONSTRAINT "playback_handoffs_request_check" CHECK ("request_id" ~ '^[A-Za-z0-9_-]{8,100}$' AND "request_hash" ~ '^[0-9a-f]{64}$')
);
--> statement-breakpoint
CREATE UNIQUE INDEX "playback_handoffs_source_request_idx" ON "playback_handoffs" ("source_session_id", "request_id");
--> statement-breakpoint
CREATE INDEX "playback_handoffs_inbox_idx" ON "playback_handoffs" ("user_id", "profile_id", "target_session_id", "expires_at");
--> statement-breakpoint
CREATE INDEX "playback_handoffs_created_idx" ON "playback_handoffs" ("user_id", "created_at");
--> statement-breakpoint
CREATE TABLE "viewing_events" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "user_id" uuid NOT NULL,
  "profile_id" uuid NOT NULL,
  "session_id" uuid NOT NULL,
  "event_id" text NOT NULL,
  "playback_session_id" text NOT NULL,
  "sequence" integer NOT NULL,
  "anime_id" text NOT NULL,
  "episode_id" text NOT NULL,
  "title" text NOT NULL,
  "genres" jsonb DEFAULT '[]'::jsonb NOT NULL,
  "metadata_source" text DEFAULT 'catalog' NOT NULL,
  "played_seconds" double precision NOT NULL,
  "started_at" timestamptz NOT NULL,
  "occurred_at" timestamptz NOT NULL,
  "received_at" timestamptz DEFAULT now() NOT NULL,
  CONSTRAINT "viewing_events_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "users" ("id") ON DELETE CASCADE,
  CONSTRAINT "viewing_events_session_id_user_sessions_id_fk" FOREIGN KEY ("session_id") REFERENCES "user_sessions" ("id") ON DELETE CASCADE,
  CONSTRAINT "viewing_events_owned_profile_fk" FOREIGN KEY ("user_id", "profile_id") REFERENCES "viewing_profiles" ("user_id", "id") ON DELETE CASCADE,
  CONSTRAINT "viewing_events_sequence_check" CHECK ("sequence" >= 0),
  CONSTRAINT "viewing_events_seconds_check" CHECK ("played_seconds" > 0 AND "played_seconds" <= 60),
  CONSTRAINT "viewing_events_interval_check" CHECK ("started_at" < "occurred_at" AND abs(extract(epoch FROM ("occurred_at" - "started_at")) - "played_seconds") < 0.001),
  CONSTRAINT "viewing_events_metadata_check" CHECK ("metadata_source" = 'catalog' AND char_length("title") BETWEEN 1 AND 300 AND jsonb_typeof("genres") = 'array' AND jsonb_array_length("genres") <= 20),
  CONSTRAINT "viewing_events_ids_check" CHECK ("event_id" ~ '^[A-Za-z0-9_-]{8,100}$' AND "playback_session_id" ~ '^[A-Za-z0-9_-]{8,100}$')
);
--> statement-breakpoint
CREATE UNIQUE INDEX "viewing_events_event_idx" ON "viewing_events" ("user_id", "profile_id", "session_id", "event_id");
--> statement-breakpoint
CREATE UNIQUE INDEX "viewing_events_sequence_idx" ON "viewing_events" ("user_id", "profile_id", "session_id", "playback_session_id", "sequence");
--> statement-breakpoint
CREATE INDEX "viewing_events_scope_time_idx" ON "viewing_events" ("user_id", "profile_id", "occurred_at");
--> statement-breakpoint
CREATE INDEX "viewing_events_sid_time_idx" ON "viewing_events" ("user_id", "session_id", "occurred_at");
--> statement-breakpoint
CREATE INDEX "viewing_events_coverage_idx" ON "viewing_events" ("user_id", "profile_id", "started_at");
