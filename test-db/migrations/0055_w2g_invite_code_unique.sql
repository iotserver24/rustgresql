-- `w2g_rooms.invite_code` is declared `.notNull().unique()` in schema.ts and there is a
-- `w2g_rooms_invite_code_idx` in the table definition, but NEITHER was ever emitted into
-- a .sql migration (0020 creates the table without them). Uniqueness was therefore
-- enforced only by the 10-attempt retry loop in generateInviteCode(), so a collision
-- would have produced two rooms sharing a code — and every lookup goes through
-- getRoomByInviteCode(), which would then pick an arbitrary one.
--
-- Wrapped so a pre-existing duplicate logs instead of aborting the deploy.
DO $$ BEGIN
  ALTER TABLE "w2g_rooms" ADD CONSTRAINT "w2g_rooms_invite_code_unique" UNIQUE ("invite_code");
EXCEPTION
  WHEN duplicate_object THEN
    RAISE NOTICE 'w2g_rooms_invite_code_unique already present, skipping';
  WHEN unique_violation THEN
    RAISE WARNING 'w2g_rooms has duplicate invite_code values; unique constraint NOT added. Deduplicate then re-run.';
END $$;
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "w2g_rooms_invite_code_idx" ON "w2g_rooms" ("invite_code");
