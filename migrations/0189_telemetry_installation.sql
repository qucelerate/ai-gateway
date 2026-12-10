-- Opt-in anonymous telemetry (D-050). One row, created by the worker the
-- first time telemetry is on: the installation's random id, which is all
-- that ties one day's report to the next, and when it was last reported, so
-- that one worker replica sends one report a day. Nothing is written while
-- telemetry is off; deleting the row gives the installation a new id.
CREATE TABLE gateway.telemetry_installation (
    singleton BOOLEAN PRIMARY KEY DEFAULT TRUE CONSTRAINT telemetry_installation_singleton_ck CHECK (singleton),
    installation_id UUID NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    reported_at TIMESTAMPTZ
);
