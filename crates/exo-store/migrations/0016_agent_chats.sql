-- The agent's chats: what the user asked about this account's mail and calendar, the steps the
-- agent took and what it answered. The mail server has no copy, so Clear Cache and Restart keeps
-- them.
CREATE TABLE "agent_chats" (
    "id" TEXT NOT NULL,
    "title" TEXT NOT NULL,
    "created_at" TEXT NOT NULL,
    "updated_at" TEXT NOT NULL,
    PRIMARY KEY ("id")
);
-- #[toasty::breakpoint]
CREATE TABLE "agent_messages" (
    "id" TEXT NOT NULL,
    "chat_id" TEXT NOT NULL,
    "number" INTEGER NOT NULL,
    "role" TEXT NOT NULL,
    "text" TEXT NOT NULL,
    "context" TEXT NOT NULL,
    "state" TEXT NOT NULL,
    "note" TEXT,
    "session" BIGINT,
    "created_at" TEXT NOT NULL,
    PRIMARY KEY ("id")
);
-- #[toasty::breakpoint]
CREATE INDEX "index_agent_messages_by_chat_id" ON "agent_messages" ("chat_id");
-- #[toasty::breakpoint]
CREATE TABLE "agent_steps" (
    "message_id" TEXT NOT NULL,
    "number" INTEGER NOT NULL,
    "tool" TEXT NOT NULL,
    "arguments" TEXT NOT NULL,
    "outcome" TEXT NOT NULL,
    PRIMARY KEY ("message_id", "number")
);
