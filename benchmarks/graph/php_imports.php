<?php
// php -n php_imports.php PROJECT TAKEN_JSON > oracle.json
declare(strict_types=1);

function tokens(string $source): array
{
    return array_values(array_filter(token_get_all($source), static fn ($token) =>
        !is_array($token) || !in_array($token[0], [T_WHITESPACE, T_COMMENT, T_DOC_COMMENT], true)));
}

function tokenText(mixed $token): string
{
    return is_array($token) ? $token[1] : $token;
}

function singleQuoted(string $literal): string
{
    if (!str_starts_with($literal, "'")) {
        throw new RuntimeException('Expected a single-quoted Composer literal');
    }
    return strtr(substr($literal, 1, -1), ["\\\\" => "\\", "\\'" => "'"]);
}

// Read the data grammar of the standard generated maps without requiring a project PHP file.
function composerMap(string $root, string $name, bool $psr4): array
{
    $path = "$root/vendor/composer/$name";
    if (!is_file($path)) {
        return [];
    }
    $parts = tokens(file_get_contents($path));
    $i = 0;
    while (isset($parts[$i]) && (is_array($parts[$i]) ? $parts[$i][0] : null) !== T_RETURN) {
        ++$i;
    }
    ++$i;
    $expect = static function (string $expected) use (&$i, $parts): void {
        if (!isset($parts[$i]) || tokenText($parts[$i++]) !== $expected) {
            throw new RuntimeException('Unexpected Composer map structure');
        }
    };
    $readPath = static function () use (&$i, $parts, $root, $expect): string {
        $base = match (tokenText($parts[$i++])) {
            '$baseDir' => $root,
            '$vendorDir' => "$root/vendor",
            default => throw new RuntimeException('Unexpected Composer map path base'),
        };
        $expect('.');
        return $base . singleQuoted(tokenText($parts[$i++]));
    };
    $expect('array');
    $expect('(');
    $result = [];
    while (tokenText($parts[$i]) !== ')') {
        $key = singleQuoted(tokenText($parts[$i++]));
        $expect('=>');
        if ($psr4) {
            $expect('array');
            $expect('(');
            $paths = [$readPath()];
            while (tokenText($parts[$i]) === ',') {
                ++$i;
                if (tokenText($parts[$i]) !== ')') {
                    $paths[] = $readPath();
                }
            }
            $expect(')');
            $result[$key] = $paths;
        } else {
            $result[strtolower($key)] = $readPath();
        }
        if (tokenText($parts[$i]) === ',') {
            ++$i;
        }
    }
    return $result;
}

/** Yield entries from namespace-level use statements; closure captures and trait uses are excluded. */
function imports(string $source): iterable
{
    $parts = tokens($source);
    $depth = $namespaceDepth = 0;
    $namespaceOpening = null;
    foreach ($parts as $i => $token) {
        $kind = is_array($token) ? $token[0] : null;
        if ($kind === T_NAMESPACE && $depth === 0) {
            $j = $i + 1;
            while (isset($parts[$j]) && !in_array($parts[$j], ['{', ';'], true)) {
                ++$j;
            }
            $namespaceOpening = ($parts[$j] ?? null) === '{' ? $j : null;
        }
        if ($token === '{' || $kind === T_CURLY_OPEN || $kind === T_DOLLAR_OPEN_CURLY_BRACES) {
            ++$depth;
            if ($namespaceOpening === $i) {
                $namespaceDepth = $depth;
            }
        } elseif ($token === '}') {
            --$depth;
            if ($depth < $namespaceDepth) {
                $namespaceDepth = 0;
            }
        }
        if ($kind !== T_USE || $depth !== $namespaceDepth || ($parts[$i + 1] ?? null) === '(') {
            continue;
        }
        $j = $i + 1;
        $default = tokenText($parts[$j]);
        if (in_array(strtolower($default), ['const', 'function'], true)) {
            ++$j;
        } else {
            $default = 'class';
        }
        $prefix = '';
        $statement = [];
        while (isset($parts[$j]) && $parts[$j] !== ';') {
            $kind = strtolower(tokenText($parts[$j]));
            if (in_array($kind, ['const', 'function'], true)) {
                ++$j;
            } else {
                $kind = strtolower($default);
            }
            $name = '';
            while (isset($parts[$j]) && !in_array($parts[$j], ['{', '}', ',', ';'], true)
                && strtolower(tokenText($parts[$j])) !== 'as') {
                $name .= tokenText($parts[$j++]);
            }
            if (($parts[$j] ?? null) === '{') {
                $prefix = ltrim($name, '\\');
                ++$j;
                continue;
            }
            if ($name !== '') {
                $qualified = ltrim($prefix . $name, '\\');
                $slash = strrpos($qualified, '\\');
                $namespace = $slash === false ? '' : substr($qualified, 0, $slash);
                if ($prefix === '') {
                    yield [$token[2], $namespace, [[$qualified, $kind]]];
                } else {
                    $statement[$namespace][] = [$qualified, $kind];
                }
            }
            if (strtolower(tokenText($parts[$j] ?? '')) === 'as') {
                $j += 2;
            }
            while (in_array($parts[$j] ?? null, ['}', ','], true)) {
                if ($parts[$j] === '}') {
                    $prefix = '';
                }
                ++$j;
            }
        }
        foreach ($statement as $namespace => $names) {
            yield [$token[2], (string) $namespace, $names];
        }
    }
}

function resolveClass(string $name, array $classmap, array $psr4): ?string
{
    $key = strtolower($name);
    if (isset($classmap[$key])) {
        return realpath($classmap[$key]) ?: null;
    }
    $relative = str_replace('\\', '/', $name) . '.php';
    for ($pos = strrpos($name, '\\'); $pos !== false; $pos = strrpos(substr($name, 0, $pos), '\\')) {
        $prefix = substr($name, 0, $pos + 1);
        foreach ($psr4[$prefix] ?? [] as $dir) {
            $path = "$dir/" . substr($relative, $pos + 1);
            if (is_file($path)) {
                return realpath($path) ?: null;
            }
        }
    }
    foreach ($psr4[''] ?? [] as $dir) {
        if (is_file("$dir/$relative")) {
            return realpath("$dir/$relative") ?: null;
        }
    }
    return null;
}

if ($argc !== 3) {
    fwrite(STDERR, "usage: php_imports.php PROJECT TAKEN_JSON\n");
    exit(2);
}

$root = realpath($argv[1]);
$taken = array_fill_keys(json_decode(file_get_contents($argv[2]), true, 512, JSON_THROW_ON_ERROR), true);
$classmap = composerMap($root, 'autoload_classmap.php', false);
$psr4 = composerMap($root, 'autoload_psr4.php', true);
$rows = [];
foreach ($taken as $path => $_) {
    if (strtolower(pathinfo($path, PATHINFO_EXTENSION)) !== 'php') {
        continue;
    }
    foreach (imports(file_get_contents("$root/$path")) as [$line, $spec, $names]) {
        $targets = [];
        foreach ($names as [$name, $kind]) {
            $target = $kind === 'class' ? resolveClass($name, $classmap, $psr4) : null;
            if ($target !== null && str_starts_with($target, "$root/")) {
                $relative = substr($target, strlen($root) + 1);
                if (isset($taken[$relative])) {
                    $targets[$relative] = true;
                }
            }
        }
        $rows[] = ['path' => $path, 'line' => $line, 'spec' => $spec,
            'names' => array_column($names, 0), 'paths' => array_keys($targets)];
    }
}
echo json_encode(['imports' => $rows], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES), "\n";
