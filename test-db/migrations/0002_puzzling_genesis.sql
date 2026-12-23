CREATE TABLE "continue_watching_entries" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"user_id" uuid NOT NULL,
	"anime_id" text NOT NULL,
	"continue_id" text,
	"episode_id" text NOT NULL,
	"current_time" double precision DEFAULT 0 NOT NULL,
	"duration" double precision DEFAULT 0 NOT NULL,
	"language" text,
	"server" text,
	"removed" boolean DEFAULT false NOT NULL,
	"payload" jsonb NOT NULL,
	"last_updated" timestamp with time zone,
	"synced_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
CREATE TABLE "watchlist_entries" (
	"id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"user_id" uuid NOT NULL,
	"anime_id" text NOT NULL,
	"folder" text NOT NULL,
	"notes" text,
	"reanime_item_id" text,
	"payload" jsonb NOT NULL,
	"last_updated" timestamp with time zone,
	"synced_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "project_r_token" text;--> statement-breakpoint
ALTER TABLE "users" ADD COLUMN "library_synced_at" timestamp with time zone;--> statement-breakpoint
ALTER TABLE "continue_watching_entries" ADD CONSTRAINT "continue_watching_entries_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "public"."users"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "watchlist_entries" ADD CONSTRAINT "watchlist_entries_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "public"."users"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
CREATE UNIQUE INDEX "continue_watching_user_anime_ep_idx" ON "continue_watching_entries" USING btree ("user_id","anime_id","episode_id");--> statement-breakpoint
CREATE INDEX "continue_watching_user_updated_idx" ON "continue_watching_entries" USING btree ("user_id","last_updated" DESC NULLS LAST);--> statement-breakpoint
CREATE UNIQUE INDEX "watchlist_entries_user_anime_idx" ON "watchlist_entries" USING btree ("user_id","anime_id");--> statement-breakpoint
CREATE INDEX "watchlist_entries_user_folder_idx" ON "watchlist_entries" USING btree ("user_id","folder");