CREATE TABLE IF NOT EXISTS "premium_checkout_sessions" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "user_id" uuid NOT NULL REFERENCES "users"("id") ON DELETE cascade,
  "external_user_id" text NOT NULL,
  "status" text DEFAULT 'pending' NOT NULL,
  "expires_at" timestamp with time zone NOT NULL,
  "used_at" timestamp with time zone,
  "created_at" timestamp with time zone DEFAULT now() NOT NULL
);

CREATE INDEX IF NOT EXISTS "premium_checkout_sessions_user_created_idx"
  ON "premium_checkout_sessions" ("user_id", "created_at" DESC);

CREATE INDEX IF NOT EXISTS "premium_checkout_sessions_status_expires_idx"
  ON "premium_checkout_sessions" ("status", "expires_at");

CREATE TABLE IF NOT EXISTS "premium_payments" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "user_id" uuid NOT NULL REFERENCES "users"("id") ON DELETE cascade,
  "checkout_session_id" uuid REFERENCES "premium_checkout_sessions"("id") ON DELETE set null,
  "plan" text NOT NULL,
  "amount" integer NOT NULL,
  "currency" text NOT NULL,
  "payment_id" text NOT NULL,
  "order_id" text,
  "status" text DEFAULT 'captured' NOT NULL,
  "premium_started_at" timestamp with time zone NOT NULL,
  "premium_expires_at" timestamp with time zone NOT NULL,
  "raw" jsonb DEFAULT '{}'::jsonb NOT NULL,
  "created_at" timestamp with time zone DEFAULT now() NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS "premium_payments_payment_id_idx"
  ON "premium_payments" ("payment_id");

CREATE INDEX IF NOT EXISTS "premium_payments_user_created_idx"
  ON "premium_payments" ("user_id", "created_at" DESC);
