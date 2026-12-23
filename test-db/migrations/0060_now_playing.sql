ALTER TABLE "users" ADD COLUMN "share_now_playing" boolean DEFAULT false NOT NULL;
--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "now_playing_key" text;
--> statement-breakpoint
CREATE TABLE "now_playing" (
  "user_id" uuid PRIMARY KEY NOT NULL,
  "watching" boolean DEFAULT false NOT NULL,
  "paused" boolean DEFAULT false NOT NULL,
  "anime_title" text,
  "anilist_id" text,
  "episode_number" integer,
  "current_time" double precision,
  "duration" double precision,
  "cover_image" text,
  "updated_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
ALTER TABLE "now_playing" ADD CONSTRAINT "now_playing_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "public"."users"("id") ON DELETE cascade ON UPDATE no action;
