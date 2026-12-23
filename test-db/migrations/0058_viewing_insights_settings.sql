-- Persisted reporting policy only. Existing events are unchanged; no progress backfill.
CREATE TABLE "viewing_insights_settings" (
  "id" text PRIMARY KEY DEFAULT 'default' NOT NULL,
  "enabled" boolean DEFAULT false NOT NULL,
  "starts_at" timestamptz,
  "ends_at" timestamptz,
  "terms" text DEFAULT '' NOT NULL,
  "terms_version" text DEFAULT '' NOT NULL,
  "recap_enabled" boolean DEFAULT false NOT NULL,
  "revision" integer DEFAULT 1 NOT NULL,
  "updated_at" timestamptz DEFAULT now() NOT NULL,
  CONSTRAINT "viewing_insights_settings_singleton_check" CHECK ("id" = 'default'),
  CONSTRAINT "viewing_insights_settings_revision_check" CHECK ("revision" >= 1),
  CONSTRAINT "viewing_insights_settings_term_check" CHECK (
    ("starts_at" IS NULL AND "ends_at" IS NULL) OR
    ("starts_at" IS NOT NULL AND "ends_at" IS NOT NULL AND isfinite("starts_at") AND isfinite("ends_at") AND "starts_at" < "ends_at")
  ),
  CONSTRAINT "viewing_insights_settings_copy_check" CHECK (char_length("terms") <= 4000 AND char_length("terms_version") <= 80),
  CONSTRAINT "viewing_insights_settings_enabled_check" CHECK (
    NOT "enabled" OR ("starts_at" IS NOT NULL AND "ends_at" IS NOT NULL AND char_length(btrim("terms")) > 0 AND char_length(btrim("terms_version")) > 0)
  )
);
--> statement-breakpoint
INSERT INTO "viewing_insights_settings" ("id") VALUES ('default');
