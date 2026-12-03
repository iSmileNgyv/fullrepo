#!/usr/bin/env python3
"""Read Python imports with ast and resolve against source paths without loading modules."""

import argparse
import ast
import json
from pathlib import Path, PurePosixPath
import tokenize


def package_init(directory, taken):
    return next((directory / name for name in ("__init__.py", "__init__.pyi")
                 if (directory / name).as_posix() in taken), None)


def locate(roots, components, taken):
    """Resolve module components with package precedence and namespace merging."""
    if not components:
        root = roots[0]
        return package_init(root, taken), [root]
    component, *remaining = components
    namespaces = []
    for root in roots:
        directory = root / component
        init = package_init(directory, taken)
        if init is not None:
            return locate([directory], remaining, taken) if remaining else (init, [directory])
        for suffix in (".py", ".pyi"):
            file = root / (component + suffix)
            if file.as_posix() in taken:
                return (None, []) if remaining else (file, [])
        if directory.as_posix() in taken.directories:
            namespaces.append(directory)
    if remaining and namespaces:
        return locate(namespaces, remaining, taken)
    return None, namespaces


class SourcePaths(set):
    def __init__(self, paths):
        super().__init__(paths)
        self.directories = {
            parent.as_posix() for path in self for parent in PurePosixPath(path).parents
        }


def resolve(path, level, module, names, taken):
    if level:
        source_root = PurePosixPath("src") if path.is_relative_to("src") else PurePosixPath(".")
        if len(path.relative_to(source_root).parts) <= level:
            return []
        roots = [path.parents[level - 1]]
    else:
        roots = [PurePosixPath("."), PurePosixPath("src")]
    file, packages = locate(roots, module.split(".") if module else [], taken)
    targets = {file.as_posix()} if file else set()
    if packages:
        for name in names:
            if name != "*":
                subfile, _ = locate(packages, [name], taken)
                if subfile is not None:
                    targets.add(subfile.as_posix())
    return sorted(targets)


def oracle(root, taken):
    rows, errors = [], []
    for name in sorted(taken):
        path = PurePosixPath(name)
        if path.suffix.lower() not in (".py", ".pyi"):
            continue
        try:
            with tokenize.open(root / name) as source:
                tree = ast.parse(source.read(), filename=name)
        except (SyntaxError, UnicodeError) as error:
            errors.append({"path": name, "line": getattr(error, "lineno", None)})
            continue
        for node in sorted(ast.walk(tree), key=lambda n: (getattr(n, "lineno", 0),
                                                         getattr(n, "col_offset", 0))):
            if isinstance(node, ast.Import):
                imports = [(0, alias.name, []) for alias in node.names]
            elif isinstance(node, ast.ImportFrom):
                imports = [(node.level, node.module or "", [alias.name for alias in node.names])]
            else:
                continue
            for level, module, names in imports:
                rows.append({"path": name, "line": node.lineno, "spec": "." * level + module,
                             "paths": resolve(path, level, module, names, taken)})
    return {"imports": rows, "parse_errors": errors}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path)
    parser.add_argument("taken_json", type=Path)
    args = parser.parse_args()
    print(json.dumps(oracle(args.project, SourcePaths(json.loads(args.taken_json.read_text())))))
