CREATE TABLE IF NOT EXISTS "user_xp" (
  "user_id" uuid PRIMARY KEY NOT NULL REFERENCES "public"."users"("id") ON DELETE CASCADE,
  "xp" integer DEFAULT 0 NOT NULL,
  "level" integer DEFAULT 1 NOT NULL,
  "daily_xp" integer DEFAULT 0 NOT NULL,
  "daily_xp_date" text,
  "updated_at" timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE IF NOT EXISTS "xp_transactions" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "user_id" uuid NOT NULL REFERENCES "public"."users"("id") ON DELETE CASCADE,
  "amount" integer NOT NULL,
  "source" text NOT NULL,
  "source_ref" text,
  "created_at" timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE IF NOT EXISTS "level_rewards" (
  "user_id" uuid NOT NULL REFERENCES "public"."users"("id") ON DELETE CASCADE,
  "level" integer NOT NULL,
  "claimed_at" timestamp with time zone DEFAULT now() NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS "level_rewards_user_level_idx" ON "level_rewards" ("user_id", "level");
CREATE INDEX IF NOT EXISTS "xp_txns_user_created_idx" ON "xp_transactions" ("user_id", "created_at");
CREATE INDEX IF NOT EXISTS "xp_txns_source_ref_idx" ON "xp_transactions" ("user_id", "source", "source_ref");
