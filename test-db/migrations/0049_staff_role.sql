ALTER TABLE "staff_emails" ADD COLUMN IF NOT EXISTS "role" text DEFAULT 'staff' NOT NULL;
