-- Require fresh server evidence before acting on a copied observation.
UPDATE messages SET workflow_marker_recheck = 1
WHERE id IN (SELECT message_id FROM workflow_marker_observations);
DELETE FROM workflow_marker_observations;
