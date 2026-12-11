# Reads or writes one workspace file from inside the sandbox. Every path component is opened without
# following symbolic links, relative to the directory before it, so a link cannot redirect the
# operation and a concurrent rename cannot race the check.
import base64, hashlib, json, os, stat, sys

request = json.load(sys.stdin)
limit = request["limit"]


def fail(code, message):
    print(json.dumps({"error": code, "message": message}))
    sys.exit(0)


def is_link(name, parent):
    try:
        return stat.S_ISLNK(os.lstat(name, dir_fd=parent).st_mode)
    except OSError:
        return False


def read(parent, name):
    try:
        # O_NONBLOCK: opening a FIFO must not hang.
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
    except FileNotFoundError:
        return None
    with os.fdopen(fd, "rb") as file:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            fail("invalid_path", "Not a regular file")
        if info.st_size > limit:
            fail("file_too_large", "The file has %d bytes; the limit is %d" % (info.st_size, limit))
        return file.read(limit + 1)[:limit]


writing = request["op"] == "write"
*folders, name = request["path"].split("/")
parent = os.open(request["root"], os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
current = name
try:
    for current in folders:
        if writing:
            try:
                os.mkdir(current, 0o755, dir_fd=parent)
            except FileExistsError:
                pass
        child = os.open(current, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
        os.close(parent)
        parent = child
    current = name
    old = read(parent, name)
    if writing:
        expected = request.get("expected_sha256")
        actual = hashlib.sha256(old).hexdigest() if old is not None else None
        if expected is not None and expected != (actual or ""):
            fail("conflict", "The file changed: its hash is %s" % (actual or "none (no such file)"))
        content = request["content"].encode()
        temporary = ".fullrepo-%s" % os.urandom(8).hex()
        fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644, dir_fd=parent)
        try:
            with os.fdopen(fd, "wb") as file:
                file.write(content)
            os.replace(temporary, name, src_dir_fd=parent, dst_dir_fd=parent)
        except BaseException:
            os.unlink(temporary, dir_fd=parent)
            raise
        print(json.dumps({"sha256": hashlib.sha256(content).hexdigest(), "size": len(content), "created": old is None}))
    elif old is None:
        fail("file_not_found", "No such file")
    else:
        print(json.dumps({"content": base64.b64encode(old).decode(), "sha256": hashlib.sha256(old).hexdigest(), "size": len(old)}))
except FileNotFoundError:
    fail("file_not_found", "No such file")
except OSError as error:
    if is_link(current, parent):
        fail("symlink_refused", "Symbolic links are not followed")
    fail("no_space" if error.errno == 28 else "invalid_path", os.strerror(error.errno or 0))
