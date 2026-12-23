CREATE TABLE IF NOT EXISTS "anime_comments" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"anime_id" text NOT NULL,
	"episode_number" integer NOT NULL,
	"user_id" uuid NOT NULL,
	"parent_comment_id" uuid,
	"content" text NOT NULL,
	"is_spoiler" boolean DEFAULT false NOT NULL,
	"username" text,
	"avatar_url" text,
	"like_count" integer DEFAULT 0 NOT NULL,
	"dislike_count" integer DEFAULT 0 NOT NULL,
	"reply_count" integer DEFAULT 0 NOT NULL,
	"deleted" boolean DEFAULT false NOT NULL,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
CREATE TABLE IF NOT EXISTS "anime_comment_votes" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"comment_id" uuid NOT NULL,
	"user_id" uuid NOT NULL,
	"state" text NOT NULL,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
DO $$ BEGIN
 ALTER TABLE "anime_comments" ADD CONSTRAINT "anime_comments_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "public"."users"("id") ON DELETE cascade ON UPDATE no action;
EXCEPTION
 WHEN duplicate_object THEN null;
END $$;
--> statement-breakpoint
DO $$ BEGIN
 ALTER TABLE "anime_comment_votes" ADD CONSTRAINT "anime_comment_votes_comment_id_anime_comments_id_fk" FOREIGN KEY ("comment_id") REFERENCES "public"."anime_comments"("id") ON DELETE cascade ON UPDATE no action;
EXCEPTION
 WHEN duplicate_object THEN null;
END $$;
--> statement-breakpoint
DO $$ BEGIN
 ALTER TABLE "anime_comment_votes" ADD CONSTRAINT "anime_comment_votes_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "public"."users"("id") ON DELETE cascade ON UPDATE no action;
EXCEPTION
 WHEN duplicate_object THEN null;
END $$;
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "anime_comments_target_idx" ON "anime_comments" ("anime_id","episode_number","parent_comment_id","created_at" DESC);
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "anime_comments_parent_idx" ON "anime_comments" ("parent_comment_id","created_at");
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "anime_comments_user_idx" ON "anime_comments" ("user_id");
--> statement-breakpoint
CREATE UNIQUE INDEX IF NOT EXISTS "anime_comment_votes_comment_user_idx" ON "anime_comment_votes" ("comment_id","user_id");
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "anime_comment_votes_user_idx" ON "anime_comment_votes" ("user_id");
