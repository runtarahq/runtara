-- The native chat (conversations) subsystem is removed: external messaging
-- platforms integrate with Runtara for HITL through wait-for-signal, intake
-- webhook triggers, and control/send-signal instead.
DROP TRIGGER IF EXISTS conversation_said ON conversation_events;
DROP FUNCTION IF EXISTS runtara_conversation_said();
DROP TABLE IF EXISTS conversation_tokens;
DROP TABLE IF EXISTS conversation_events;
DROP TABLE IF EXISTS conversation_messages;
DROP TABLE IF EXISTS conversations;
