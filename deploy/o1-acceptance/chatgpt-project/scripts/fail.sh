#!/bin/sh
echo "fail-script-stdout: about to exit 3"
echo "fail-script-stderr: controlled failure" >&2
exit 3
