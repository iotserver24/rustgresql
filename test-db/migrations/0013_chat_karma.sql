CREATE TABLE IF NOT EXISTS "chat_karma" (
  "user_id" uuid PRIMARY KEY NOT NULL REFERENCES "users"("id") ON DELETE cascade,
  "points" integer DEFAULT 0 NOT NULL,
  "last_reason" text,
  "updated_at" timestamp with time zone DEFAULT now() NOT NULL
);

CREATE INDEX IF NOT EXISTS "chat_karma_points_idx" ON "chat_karma" ("points" DESC);
