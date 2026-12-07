"""Validate this skill offline. Reads local documentation only; sends no requests."""
import argparse
import ast
import hashlib
import json
from pathlib import Path, PurePosixPath, PureWindowsPath
import re
import sys
from urllib.parse import unquote, urlsplit


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source-root', type=Path, help='Optional trusted Chasm source root for hash checks only')
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    failures = []
    passed = []

    def check(condition, label):
        (passed if condition else failures).append(label)
        return condition

    def error(label, detail):
        failures.append(f'{label}: {detail}')

    def confined(base, value, label, relative_to=None):
        if not isinstance(value, str) or not value or '\x00' in value:
            error(label, 'expected a nonempty relative path')
            return None
        posix = PurePosixPath(value)
        windows = PureWindowsPath(value)
        if (posix.is_absolute() or windows.is_absolute() or windows.drive or windows.root
                or '..' in posix.parts or '..' in windows.parts or '\\' in value):
            error(label, f'absolute, parent-traversing or non-portable path rejected: {value!r}')
            return None
        try:
            candidate = ((relative_to or base) / value).resolve()
            if not candidate.is_relative_to(base):
                error(label, f'path escapes its root: {value!r}')
                return None
            return candidate
        except (OSError, RuntimeError, ValueError) as exc:
            error(label, f'invalid path: {exc}')
            return None

    def read_bytes(base, value, label, relative_to=None):
        path = confined(base, value, label, relative_to)
        if path is None:
            return None
        try:
            return path.read_bytes()
        except OSError as exc:
            error(label, f'cannot read file: {exc}')
            return None

    def read_text(base, value, label, relative_to=None):
        data = read_bytes(base, value, label, relative_to)
        if data is None:
            return None
        try:
            return data.decode('utf-8')
        except UnicodeError as exc:
            error(label, f'invalid UTF-8: {exc}')
            return None

    def read_json(value):
        text = read_text(root, value, value)
        if text is None:
            return None
        try:
            document = json.loads(text)
        except (ValueError, RecursionError) as exc:
            error(value, f'invalid JSON: {exc}')
            return None
        if not isinstance(document, dict) or not document:
            error(value, 'expected a nonempty JSON object')
            return None
        return document

    def mapping(value, label):
        if not isinstance(value, dict):
            error(label, 'expected an object')
            return {}
        return value

    def sequence(value, label):
        if not isinstance(value, list):
            error(label, 'expected an array')
            return []
        return value

    try:
        import yaml
        from jsonschema import Draft202012Validator
        from jsonschema.exceptions import SchemaError
    except ImportError as exc:
        print(json.dumps({'status': 'blocked', 'reason': str(exc), 'action': 'Use an environment that already provides PyYAML and jsonschema; no packages were installed.'}, indent=2))
        return 2

    text = read_text(root, 'SKILL.md', 'SKILL.md')
    if text is not None:
        match = re.match(r'\A---\r?\n(.*?)\r?\n---\r?\n', text, re.S)
        if check(match is not None, 'SKILL.md has YAML frontmatter'):
            try:
                front = mapping(yaml.safe_load(match.group(1)), 'SKILL.md frontmatter')
                check(front.get('name') == root.name == 'chasm-bugbounty', 'Skill name matches install directory')
                check(bool(re.fullmatch(r'[a-z0-9]+(?:-[a-z0-9]+)*', str(front.get('name', '')))), 'Skill name is kebab-case')
                check(isinstance(front.get('description'), str) and len(front['description']) > 100, 'Description includes triggering context')
                check(set(front) == {'name', 'description'}, 'No unexpected frontmatter directives')
            except yaml.YAMLError as exc:
                error('SKILL.md frontmatter', f'invalid YAML: {exc}')
        check(len(text.splitlines()) < 500, 'Entry instructions stay below 500 lines')

    links = 0
    fences = 0
    for path in sorted(root.rglob('*.md')):
        relative = path.relative_to(root).as_posix()
        content = read_text(root, relative, relative)
        if content is None:
            continue
        check('\u2014' not in content, f'{relative} contains no authored em dash')
        for target in re.findall(r'\]\(([^)]+)\)', content):
            try:
                parsed = urlsplit(target)
            except ValueError as exc:
                error(f'Link in {relative}', f'invalid URL: {exc}')
                continue
            if parsed.scheme in ('http', 'https', 'mailto') or target.startswith('#'):
                continue
            links += 1
            if PureWindowsPath(unquote(target.split('#', 1)[0])).drive:
                error(f'Link in {relative}', f'absolute or drive-relative path rejected: {target!r}')
                continue
            if parsed.scheme:
                error(f'Link in {relative}', f'unsupported URL scheme: {target!r}')
                continue
            candidate = confined(root, unquote(parsed.path), f'Link in {relative}', path.parent)
            if candidate is not None:
                check(candidate.is_file(), f'Relative reference exists: {target}')
        for block in re.findall(r'^```json\s*\n(.*?)^```\s*$', content, re.M | re.S):
            try:
                json.loads(block)
                fences += 1
            except (ValueError, RecursionError) as exc:
                error(f'JSON fence in {relative}', str(exc))

    snapshot_value = read_json('references/schema-snapshot.json')
    snapshot = mapping(snapshot_value, 'Schema snapshot') if snapshot_value is not None else {}
    validators = {}
    schemas = mapping(snapshot.get('schemas'), 'Schema snapshot schemas') if snapshot else {}
    for name, schema in schemas.items():
        try:
            Draft202012Validator.check_schema(schema)
            validators[name] = Draft202012Validator(schema)
        except (SchemaError, TypeError, ValueError) as exc:
            error(f'Schema {name}', f'invalid schema: {exc}')
    check(set(validators) == {'query', 'command', 'analysis', 'status'}, 'Four transport payload schemas loaded')
    check(snapshot.get('mcpTools') == ['chasm_query', 'chasm_command', 'chasm_request_status', 'chasm_analyze'], 'Four snapshot MCP tool names')

    examples_value = read_json('examples/requests.json')
    examples = mapping(examples_value, 'Request corpus') if examples_value is not None else {}
    seen = set()
    valid_count = 0
    invalid_count = 0
    if examples:
        check(examples.get('synthetic') is True, 'Request corpus explicitly synthetic')
        for index, value in enumerate(sequence(examples.get('examples'), 'Request corpus examples')):
            item = mapping(value, f'Request example {index}')
            name = item.get('name')
            kind = item.get('kind')
            if not isinstance(name, str) or not isinstance(kind, str) or type(item.get('expectedValid')) is not bool or 'body' not in item:
                error(f'Request example {index}', 'expected name, kind, boolean expectedValid and body')
                continue
            check(name not in seen, f'Unique request example: {name}')
            seen.add(name)
            validator = validators.get(kind)
            if validator is None:
                error(f'Request example {name}', f'unknown or invalid schema: {kind}')
                continue
            errors = list(validator.iter_errors(item['body']))
            actual_valid = not errors
            check(actual_valid == item['expectedValid'], f'Expected schema result: {name}')
            valid_count += actual_valid
            invalid_count += not actual_valid
            if actual_valid != item['expectedValid']:
                error(f'Schema details for {name}', '; '.join(err.message for err in errors[:2]))

    manifest_value = read_json('references/source-manifest.json')
    manifest = mapping(manifest_value, 'Source manifest') if manifest_value is not None else {}
    if manifest:
        check(type(manifest.get('workingTreeHasUncommittedSnapshotFiles')) is bool, 'Capture working-tree state is a boolean')
        documentation = mapping(manifest.get('bundledDocumentation'), 'Bundled documentation')
        entries = sequence(manifest.get('files'), 'Manifest files')
        source = None
        if args.source_root is not None:
            try:
                source = args.source_root.resolve(strict=True)
                if not source.is_dir():
                    error('Source root', 'not a directory')
                    source = None
            except (OSError, RuntimeError, ValueError) as exc:
                error('Source root', f'cannot resolve directory: {exc}')
        source_base = source or root
        doc_source = confined(source_base, documentation.get('source'), 'Bundled documentation source')
        bundled_path = confined(root, documentation.get('destination'), 'Bundled documentation destination')
        digest = documentation.get('sha256')
        check(isinstance(digest, str) and bool(re.fullmatch(r'[0-9a-f]{64}', digest)), 'Bundled documentation digest has SHA256 shape')
        bundled = None
        if bundled_path is not None:
            bundled = read_bytes(root, documentation.get('destination'), 'Bundled documentation')
            if bundled is not None:
                check(hashlib.sha256(bundled).hexdigest() == digest, 'Bundled application documentation digest matches manifest')
        if source is not None and doc_source is not None:
            source_doc = read_bytes(source, documentation.get('source'), 'Source application documentation')
            if source_doc is not None and bundled is not None:
                check(source_doc == bundled, 'Bundled application documentation is byte-identical to its source')
        for index, value in enumerate(entries):
            item = mapping(value, f'Manifest file {index}')
            relative = item.get('path')
            item_digest = item.get('sha256')
            path = confined(source_base, relative, f'Manifest file {index} path')
            check(isinstance(item_digest, str) and bool(re.fullmatch(r'[0-9a-f]{64}', item_digest)), f'Manifest file {index} digest has SHA256 shape')
            if source is not None and path is not None:
                data = read_bytes(source, relative, f'Source file {relative}')
                if data is not None:
                    check(hashlib.sha256(data).hexdigest() == item_digest, f'Source snapshot matches: {relative}')

    prompts_value = read_json('evals/test-prompts.json')
    prompts = mapping(prompts_value, 'Behavior prompts') if prompts_value is not None else {}
    if prompts:
        tests = sequence(prompts.get('tests'), 'Behavior prompt tests')
        check(len(tests) == 3, 'Three offline behavior prompts defined with expected criteria')
        check(all(isinstance(item, dict) and item.get('prompt') and item.get('expected') for item in tests), 'Every behavior prompt defines expected outcomes')
    for script in root.glob('scripts/*.py'):
        relative = script.relative_to(root).as_posix()
        content = read_text(root, relative, relative)
        if content is not None:
            try:
                ast.parse(content, filename=relative)
                check(True, f'Python syntax valid: {script.name}')
            except (SyntaxError, ValueError) as exc:
                error(f'Python syntax {relative}', str(exc))

    result = {'status': 'passed' if not failures else 'failed', 'skillRoot': str(root), 'checksPassed': len(passed), 'checksFailed': len(failures), 'markdownLinksChecked': links, 'jsonFencesParsed': fences, 'schemaExamplesValid': valid_count, 'schemaExamplesRejected': invalid_count, 'sourceHashesChecked': args.source_root is not None, 'networkRequests': 0, 'liveZCodeDiscoveryTested': False, 'failures': failures, 'limitations': ['JSON Schema validates shape and bounds, not live availability, entity existence, authorization, exact uint256/parser semantics or historical truth.', 'Behavior prompts require separate offline review; static metadata checks do not prove automatic skill triggering.', 'Path confinement is not a defense against a hostile local process racing filesystem replacement.']}
    print(json.dumps(result, indent=2))
    return int(bool(failures))


if __name__ == '__main__':
    sys.exit(main())
