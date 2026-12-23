CREATE TABLE IF NOT EXISTS "login_version_limits" (
  "app_version" text PRIMARY KEY NOT NULL,
  "max_non_premium_logins" integer,
  "updated_at" timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE IF NOT EXISTS "version_login_slots" (
  "user_id" uuid NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
  "app_version" text NOT NULL,
  "created_at" timestamp with time zone DEFAULT now() NOT NULL,
  PRIMARY KEY ("user_id", "app_version")
);

CREATE INDEX IF NOT EXISTS "version_login_slots_version_idx" ON "version_login_slots" ("app_version");
