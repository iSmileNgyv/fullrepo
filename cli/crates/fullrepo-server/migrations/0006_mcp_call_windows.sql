CREATE TABLE fullrepo_mcp_call_windows (
    window_start timestamptz NOT NULL,
    is_token boolean NOT NULL,
    caller_id bigint NOT NULL,
    calls bigint NOT NULL,
    PRIMARY KEY (window_start, is_token, caller_id)
);
