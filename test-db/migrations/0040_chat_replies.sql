ALTER TABLE "chat_messages" ADD COLUMN IF NOT EXISTS "reply_to_id" uuid;
ALTER TABLE "chat_messages" ADD COLUMN IF NOT EXISTS "reply_to_snapshot" jsonb;
DO $$ BEGIN
  ALTER TABLE "chat_messages"
    ADD CONSTRAINT "chat_messages_reply_to_id_chat_messages_id_fk"
    FOREIGN KEY ("reply_to_id") REFERENCES "public"."chat_messages"("id")
    ON DELETE set null ON UPDATE no action;
EXCEPTION
  WHEN duplicate_object THEN null;
END $$;
CREATE INDEX IF NOT EXISTS "chat_messages_reply_to_idx" ON "chat_messages" ("reply_to_id");
