CREATE TABLE IF NOT EXISTS "announcements" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "author_id" uuid NOT NULL REFERENCES "users"("id") ON DELETE cascade,
  "title" text NOT NULL,
  "body" text NOT NULL,
  "status" text DEFAULT 'published' NOT NULL,
  "pinned" boolean DEFAULT false NOT NULL,
  "media" jsonb DEFAULT '{}'::jsonb NOT NULL,
  "poll" jsonb DEFAULT '{}'::jsonb NOT NULL,
  "published_at" timestamp with time zone DEFAULT now(),
  "created_at" timestamp with time zone DEFAULT now() NOT NULL,
  "updated_at" timestamp with time zone DEFAULT now() NOT NULL
);
CREATE INDEX IF NOT EXISTS "announcements_status_pinned_published_idx" ON "announcements" ("status","pinned","published_at" DESC);
CREATE INDEX IF NOT EXISTS "announcements_author_created_idx" ON "announcements" ("author_id","created_at" DESC);

CREATE TABLE IF NOT EXISTS "announcement_reads" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "announcement_id" uuid NOT NULL REFERENCES "announcements"("id") ON DELETE cascade,
  "user_id" uuid NOT NULL REFERENCES "users"("id") ON DELETE cascade,
  "read_at" timestamp with time zone DEFAULT now() NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS "announcement_reads_announcement_user_idx" ON "announcement_reads" ("announcement_id","user_id");
CREATE INDEX IF NOT EXISTS "announcement_reads_user_idx" ON "announcement_reads" ("user_id");

CREATE TABLE IF NOT EXISTS "announcement_votes" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "announcement_id" uuid NOT NULL REFERENCES "announcements"("id") ON DELETE cascade,
  "user_id" uuid NOT NULL REFERENCES "users"("id") ON DELETE cascade,
  "created_at" timestamp with time zone DEFAULT now() NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS "announcement_votes_announcement_user_idx" ON "announcement_votes" ("announcement_id","user_id");
CREATE INDEX IF NOT EXISTS "announcement_votes_user_idx" ON "announcement_votes" ("user_id");

CREATE TABLE IF NOT EXISTS "announcement_poll_votes" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "announcement_id" uuid NOT NULL REFERENCES "announcements"("id") ON DELETE cascade,
  "user_id" uuid NOT NULL REFERENCES "users"("id") ON DELETE cascade,
  "option_id" text NOT NULL,
  "created_at" timestamp with time zone DEFAULT now() NOT NULL,
  "updated_at" timestamp with time zone DEFAULT now() NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS "announcement_poll_votes_announcement_user_idx" ON "announcement_poll_votes" ("announcement_id","user_id");
CREATE INDEX IF NOT EXISTS "announcement_poll_votes_user_idx" ON "announcement_poll_votes" ("user_id");
