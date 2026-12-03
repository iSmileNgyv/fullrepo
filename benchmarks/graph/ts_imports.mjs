// node ts_imports.mjs PROJECT PROJECT/node_modules/typescript TAKEN_JSON > oracle.json
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";

if (process.argv.length !== 5) {
    throw new Error("usage: ts_imports.mjs PROJECT TYPESCRIPT_DIR TAKEN_JSON");
}
const [project, typescript, manifest] = process.argv.slice(2);
const root = fs.realpathSync(project);
const ts = createRequire(import.meta.url)(path.resolve(typescript));
const taken = new Set(JSON.parse(fs.readFileSync(manifest, "utf8")));
const configs = new Map();
const diagnosticCodes = new Set();

function optionsFor(file) {
    const config = ts.findConfigFile(path.dirname(file), candidate =>
        taken.has(path.relative(root, candidate)), "tsconfig.json");
    if (!configs.has(config)) {
        let options = {};
        if (config) {
            const raw = ts.readConfigFile(config, ts.sys.readFile);
            if (raw.error) throw new Error(`tsconfig read diagnostic TS${raw.error.code}`);
            const parsed = ts.parseJsonConfigFileContent(raw.config, ts.sys, path.dirname(config), {}, config);
            for (const error of parsed.errors) diagnosticCodes.add(error.code);
            options = parsed.options;
        }
        configs.set(config, { options, cache: ts.createModuleResolutionCache(
            root, name => ts.sys.useCaseSensitiveFileNames ? name : name.toLowerCase(), options
        ) });
    }
    return configs.get(config);
}

// preProcessFile extracts the specifiers. The AST only aligns their positions
// to the import keyword (including multiline imports) and supplies resolution mode.
function locations(source, options) {
    const found = new Map();
    function visit(node) {
        let literal;
        if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) {
            literal = node.moduleSpecifier;
        } else if (ts.isImportEqualsDeclaration(node) && ts.isExternalModuleReference(node.moduleReference)) {
            literal = node.moduleReference.expression;
        } else if (ts.isCallExpression(node) && (node.expression.kind === ts.SyntaxKind.ImportKeyword
                   || (ts.isIdentifier(node.expression) && node.expression.text === "require"))) {
            literal = node.arguments[0];
        } else if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument)) {
            literal = node.argument.literal;
        }
        if (literal && ts.isStringLiteralLike(literal)) {
            const position = literal.getStart(source);
            const statement = source.getLineAndCharacterOfPosition(node.getStart(source)).line + 1;
            const mode = ts.getModeForUsageLocation?.(source, literal, options);
            const entry = { statement, mode };
            found.set(position, entry);
            found.set(position + 1, entry);
        }
        ts.forEachChild(node, visit);
    }
    visit(source);
    return found;
}

const imports = [];
const parseErrors = [];
for (const relative of [...taken].sort()) {
    if (!/\.(?:[cm]?[jt]s|[jt]sx)$/i.test(relative)) continue;
    const file = path.join(root, relative);
    const content = ts.sys.readFile(file);
    const { options, cache } = optionsFor(file);
    const source = ts.createSourceFile(file, content, {
        languageVersion: options.target ?? ts.ScriptTarget.Latest,
        impliedNodeFormat: ts.getImpliedNodeFormatForFile?.(file, undefined, ts.sys, options),
    }, true);
    for (const error of source.parseDiagnostics) parseErrors.push({ path: relative, code: error.code });
    const positions = locations(source, options);
    for (const entry of ts.preProcessFile(content, true, true).importedFiles) {
        const site = positions.get(entry.pos);
        const line = site?.statement ?? source.getLineAndCharacterOfPosition(entry.pos).line + 1;
        const resolution = ts.resolveModuleName(entry.fileName, file, options, ts.sys, cache,
            undefined, site?.mode).resolvedModule;
        const target = resolution && path.relative(root, resolution.resolvedFileName);
        imports.push({ path: relative, line, spec: entry.fileName, paths: taken.has(target) ? [target] : [] });
    }
}
console.log(JSON.stringify({ imports, typescript: ts.version, parse_errors: parseErrors,
    tsconfig_diagnostic_codes: [...diagnosticCodes].sort((a, b) => a - b) }));
