CREATE TABLE "ai_chat_quota" (
	"user_id" uuid PRIMARY KEY NOT NULL REFERENCES "public"."users"("id") ON DELETE cascade,
	"used" integer DEFAULT 0 NOT NULL,
	"day_key" text NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL
);
