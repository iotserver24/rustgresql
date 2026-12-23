ALTER TABLE "chat_messages" ADD COLUMN IF NOT EXISTS "is_pinned" boolean DEFAULT false NOT NULL;
ALTER TABLE "chat_messages" ADD COLUMN IF NOT EXISTS "pinned_at" timestamp with time zone;
ALTER TABLE "chat_messages" ADD COLUMN IF NOT EXISTS "pinned_by" uuid REFERENCES "users"("id") ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS "chat_messages_room_pinned_idx" ON "chat_messages" ("room_id", "is_pinned");
