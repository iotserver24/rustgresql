CREATE TABLE IF NOT EXISTS "w2g_rooms" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"host_user_id" uuid NOT NULL,
	"invite_code" text NOT NULL,
	"room_name" text NOT NULL,
	"password_hash" text,
	"status" text DEFAULT 'open' NOT NULL,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL,
	"last_active_at" timestamp with time zone DEFAULT now() NOT NULL,
	"anime_id" text,
	"anilist_id" integer,
	"mal_id" integer,
	"episode_number" integer DEFAULT 1,
	"server" text DEFAULT 'suzu',
	"language" text,
	"quality" text,
	"anime_title" text,
	"anime_poster" text,
	"player_state" jsonb DEFAULT '{"playing":false,"currentTime":0,"timestamp":0}' NOT NULL
);
--> statement-breakpoint
CREATE TABLE IF NOT EXISTS "w2g_room_members" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"room_id" uuid NOT NULL,
	"user_id" uuid NOT NULL,
	"joined_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
DO $$ BEGIN
 ALTER TABLE "w2g_rooms" ADD CONSTRAINT "w2g_rooms_host_user_id_users_id_fk" FOREIGN KEY ("host_user_id") REFERENCES "public"."users"("id") ON DELETE cascade ON UPDATE no action;
EXCEPTION
 WHEN duplicate_object THEN null;
END $$;
--> statement-breakpoint
DO $$ BEGIN
 ALTER TABLE "w2g_room_members" ADD CONSTRAINT "w2g_room_members_room_id_w2g_rooms_id_fk" FOREIGN KEY ("room_id") REFERENCES "public"."w2g_rooms"("id") ON DELETE cascade ON UPDATE no action;
EXCEPTION
 WHEN duplicate_object THEN null;
END $$;
--> statement-breakpoint
DO $$ BEGIN
 ALTER TABLE "w2g_room_members" ADD CONSTRAINT "w2g_room_members_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "public"."users"("id") ON DELETE cascade ON UPDATE no action;
EXCEPTION
 WHEN duplicate_object THEN null;
END $$;
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "w2g_rooms_status_active_idx" ON "w2g_rooms" ("status","last_active_at" DESC);
--> statement-breakpoint
CREATE UNIQUE INDEX IF NOT EXISTS "w2g_members_room_user_idx" ON "w2g_room_members" ("room_id","user_id");
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "w2g_members_room_idx" ON "w2g_room_members" ("room_id");
