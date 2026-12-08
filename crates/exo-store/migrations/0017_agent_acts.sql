-- The agent's acts: each change it made to this account's mail or calendar, and each one it
-- proposed for the user to decide on, tied to the chat and the answer that made it. The mail
-- server has no copy, so Clear Cache and Restart keeps them.
CREATE TABLE "agent_acts" (
    "id" TEXT NOT NULL,
    "chat_id" TEXT NOT NULL,
    "message_id" TEXT NOT NULL,
    "number" INTEGER NOT NULL,
    "kind" TEXT NOT NULL,
    "state" TEXT NOT NULL,
    "payload" TEXT NOT NULL,
    "note" TEXT,
    "created_at" TEXT NOT NULL,
    "decided_at" TEXT,
    PRIMARY KEY ("id")
);
-- #[toasty::breakpoint]
CREATE INDEX "index_agent_acts_by_chat_id" ON "agent_acts" ("chat_id");
