ALTER TABLE "user_game_state" ADD COLUMN IF NOT EXISTS "current_streak" integer DEFAULT 0 NOT NULL;
--> statement-breakpoint
ALTER TABLE "user_game_state" ADD COLUMN IF NOT EXISTS "game_wins" integer DEFAULT 0 NOT NULL;
--> statement-breakpoint
ALTER TABLE "user_game_state" ADD COLUMN IF NOT EXISTS "game_losses" integer DEFAULT 0 NOT NULL;
--> statement-breakpoint
ALTER TABLE "user_game_state" ADD COLUMN IF NOT EXISTS "mines_plays" integer DEFAULT 0 NOT NULL;
--> statement-breakpoint
ALTER TABLE "user_game_state" ADD COLUMN IF NOT EXISTS "crash_plays" integer DEFAULT 0 NOT NULL;
--> statement-breakpoint
ALTER TABLE "user_game_state" ADD COLUMN IF NOT EXISTS "higher_lower_plays" integer DEFAULT 0 NOT NULL;
--> statement-breakpoint
ALTER TABLE "user_game_state" ADD COLUMN IF NOT EXISTS "anime_guess_plays" integer DEFAULT 0 NOT NULL;
--> statement-breakpoint
ALTER TABLE "user_game_state" ADD COLUMN IF NOT EXISTS "trivia_plays" integer DEFAULT 0 NOT NULL;
--> statement-breakpoint
ALTER TABLE "user_game_state" ADD COLUMN IF NOT EXISTS "daily_games_day" text;
--> statement-breakpoint
ALTER TABLE "user_game_state" ADD COLUMN IF NOT EXISTS "daily_game_rewards" integer DEFAULT 0 NOT NULL;
--> statement-breakpoint
CREATE TABLE IF NOT EXISTS "game_sessions" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
  "user_id" uuid NOT NULL,
  "game_type" text NOT NULL,
  "state" text DEFAULT 'playing' NOT NULL,
  "bet" integer DEFAULT 0 NOT NULL,
  "payload" jsonb DEFAULT '{}'::jsonb NOT NULL,
  "expires_at" timestamp with time zone NOT NULL,
  "ended_at" timestamp with time zone,
  "created_at" timestamp with time zone DEFAULT now() NOT NULL,
  "updated_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "game_sessions_user_state_idx" ON "game_sessions" USING btree ("user_id","state","game_type");
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "game_sessions_user_created_idx" ON "game_sessions" USING btree ("user_id","created_at" DESC);
--> statement-breakpoint
CREATE INDEX IF NOT EXISTS "game_sessions_expires_idx" ON "game_sessions" USING btree ("expires_at");
--> statement-breakpoint
DO $$ BEGIN
 ALTER TABLE "game_sessions" ADD CONSTRAINT "game_sessions_user_id_users_id_fk" FOREIGN KEY ("user_id") REFERENCES "public"."users"("id") ON DELETE cascade ON UPDATE no action;
EXCEPTION
 WHEN duplicate_object THEN null;
END $$;
