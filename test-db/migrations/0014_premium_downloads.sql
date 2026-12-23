ALTER TABLE "users" ADD COLUMN "premium_plan" text;
ALTER TABLE "users" ADD COLUMN "premium_source" text;
ALTER TABLE "users" ADD COLUMN "premium_started_at" timestamp with time zone;
ALTER TABLE "users" ADD COLUMN "premium_expires_at" timestamp with time zone;
