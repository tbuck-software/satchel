-- Scripts on the server that Satchel did not write, as last listed, shown
-- read-only (JSON list of name, active flag and capped content).
ALTER TABLE managesieve_accounts ADD COLUMN foreign_scripts TEXT NOT NULL DEFAULT '[]';
