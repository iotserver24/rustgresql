UPDATE "chat_karma"
SET
  "points" = 0,
  "last_reason" = NULL,
  "updated_at" = now();
