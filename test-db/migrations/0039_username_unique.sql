-- Idempotent: constraint/index may already exist from a prior apply.
DO $$ BEGIN
  IF NOT EXISTS (
    SELECT 1
    FROM pg_constraint
    WHERE conname = 'users_username_unique'
  ) AND NOT EXISTS (
    SELECT 1
    FROM pg_class c
    JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relname = 'users_username_unique'
      AND n.nspname = 'public'
  ) THEN
    ALTER TABLE "users" ADD CONSTRAINT "users_username_unique" UNIQUE ("username");
  END IF;
END $$;
