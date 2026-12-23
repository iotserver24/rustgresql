CREATE TABLE IF NOT EXISTS "tv_pair_codes" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "user_code" text NOT NULL,
  "poll_secret" text NOT NULL,
  "status" text DEFAULT 'pending' NOT NULL,
  "device_name" text,
  "os" text,
  "app_version" text,
  "user_agent" text,
  "ip_address" text,
  "location_label" text,
  "user_id" uuid REFERENCES "users"("id") ON DELETE set null,
  "result_anisurge_token" text,
  "result_project_r_token" text,
  "result_anisurge_user_id" uuid,
  "result_session_id" uuid,
  "result_user_json" jsonb,
  "expires_at" timestamp with time zone NOT NULL,
  "approved_at" timestamp with time zone,
  "consumed_at" timestamp with time zone,
  "created_at" timestamp with time zone DEFAULT now() NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS "tv_pair_codes_user_code_uidx" ON "tv_pair_codes" ("user_code");
CREATE INDEX IF NOT EXISTS "tv_pair_codes_status_expires_idx" ON "tv_pair_codes" ("status", "expires_at");
CREATE INDEX IF NOT EXISTS "tv_pair_codes_created_idx" ON "tv_pair_codes" ("created_at");
