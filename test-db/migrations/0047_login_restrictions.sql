CREATE TABLE IF NOT EXISTS "login_restrictions" (
  "id" text PRIMARY KEY DEFAULT 'default' NOT NULL,
  "require_premium" boolean DEFAULT false NOT NULL,
  "require_discord" boolean DEFAULT false NOT NULL,
  "min_version" text,
  "updated_at" timestamp with time zone DEFAULT now() NOT NULL
);

INSERT INTO "login_restrictions" ("id", "require_premium", "require_discord", "min_version") VALUES
  ('default', false, false, null)
ON CONFLICT ("id") DO NOTHING;
