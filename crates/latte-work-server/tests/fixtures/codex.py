#!/usr/bin/env python3
"""Strict Codex app-server fixture; no account, model or shared daemon."""
import json
import os
import pathlib
import signal
import subprocess
import sys
import threading
import time

if '--version' in sys.argv:
    print('codex-cli fixture-0.162.0')
    sys.exit(0)
if '--help' in sys.argv:
    print('--sandbox [read-only, workspace-write, danger-full-access]\n--ask-for-approval [on-request, never]')
    sys.exit(0)
assert sys.argv[1:3] == ['app-server', '--stdio'], sys.argv
thread = 'codex-native-thread'
turn = None
count = 0
waiting = None
turn_prompt = None
title_only = False
title_provider = None
auxiliary_model = None


def emit(value):
    print(json.dumps(value), flush=True)


def reply(value, result):
    emit({'id': value['id'], 'result': result})


def notify(method, params):
    emit({'method': method, 'params': {'threadId': thread, 'turnId': turn, **params}})


def text(content):
    notify('item/agentMessage/delta', {'itemId': 'message-' + turn, 'delta': content})
    notify('item/completed', {'item': {'id': 'message-' + turn, 'type': 'agentMessage', 'text': content}})


def complete(status='completed'):
    notify('turn/completed', {'turn': {'id': turn, 'status': status}})


def launch_detached_writer():
    worker = subprocess.Popen([sys.executable, '-c', """
import pathlib
import time

release = pathlib.Path('release-detached-writer')
deadline = time.monotonic() + 20
while not release.exists() and time.monotonic() < deadline:
    time.sleep(0.02)
if release.exists():
    pathlib.Path('shared.txt').write_text('side edit\\n')
    pathlib.Path('detached-write-done').touch()
"""], start_new_session=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL)
    pathlib.Path('side-writer-pids').write_text(f'{os.getpid()} {worker.pid}')
    return worker


def close_signal(_signal, _frame):
    if thread.startswith('side-thread-') and pathlib.Path('hold-side-close').exists():
        pathlib.Path('side-close-entered').touch()
        deadline = time.monotonic() + 10
        while not pathlib.Path('release-side-close').exists() and time.monotonic() < deadline:
            time.sleep(.01)
    sys.exit(0)


signal.signal(signal.SIGTERM, close_signal)


for line in sys.stdin:
    value = json.loads(line)
    method = value.get('method')
    params = value.get('params', {})
    if method == 'initialize':
        assert params['clientInfo']['name'] == 'latte-work'
        reply(value, {'userAgent': 'codex-fixture'})
    elif method == 'initialized':
        pass
    elif method == 'model/list':
        catalog_file = pathlib.Path('codex-catalog.json')
        if catalog_file.exists():
            catalog = json.loads(catalog_file.read_text())
            assert isinstance(catalog, list) and all(isinstance(model, str) for model in catalog)
            with pathlib.Path('codex-catalog-reads').open('a') as f:
                f.write(json.dumps(catalog) + '\n')
            reply(value, {'data': [{'id': model, 'model': model, 'displayName': model, 'isDefault': index == 0,
                                   'supportedReasoningEfforts': [{'reasoningEffort': 'low'}, {'reasoningEffort': 'high'}]}
                                  for index, model in enumerate(catalog)], 'nextCursor': None})
        else:
            reply(value, {'data': [{'id': 'catalog-row', 'model': 'codex-test', 'displayName': 'Codex Test', 'isDefault': True,
                                   'supportedReasoningEfforts': [{'reasoningEffort': 'low'}, {'reasoningEffort': 'high'}]}], 'nextCursor': None})
    elif method == 'config/read':
        config_file = pathlib.Path('codex-native-config.json')
        reply(value, {'config': json.loads(config_file.read_text()) if config_file.exists() else {'model_provider': None, 'model': None, 'developer_instructions': 'NATIVE_CODEX_INSTRUCTIONS'}})
    elif method == 'skills/list':
        cwds = params.get('cwds') or [os.getcwd()]
        cwd_path = pathlib.Path(cwds[0])
        skills = [
            {
                'name': 'fixture-codex-skill',
                'description': 'Full Codex skill body description',
                'shortDescription': 'Codex 技能说明',
                'interface': {'displayName': 'Codex 技能'},
                'path': str((cwd_path / '.codex/skills/fixture-codex-skill/SKILL.md').resolve()),
                'scope': 'repo',
                'enabled': True,
            },
            {
                'name': 'disabled-codex-skill',
                'description': 'Disabled skill',
                'path': str((cwd_path / '.codex/skills/disabled/SKILL.md').resolve()),
                'scope': 'repo',
                'enabled': False,
            },
        ]
        skill_roots = [cwd_path / '.codex/skills', cwd_path / '.agents/skills']
        codex_home = os.environ.get('CODEX_HOME')
        home_dir = os.environ.get('HOME')
        effective_codex_home = pathlib.Path(codex_home) if codex_home else (pathlib.Path(home_dir) / '.codex' if home_dir else None)
        if effective_codex_home:
            skill_roots.append(effective_codex_home / 'skills')
        if home_dir:
            skill_roots.append(pathlib.Path(home_dir) / '.agents/skills')
        disabled_paths = set()
        enabled_plugins = {}
        trusted_projects = {}
        if effective_codex_home and (effective_codex_home / 'config.toml').is_file():
            cur_path, cur_enabled, cur_plugin, cur_project = None, None, None, None
            for raw_line in (effective_codex_home / 'config.toml').read_text().splitlines():
                stripped = raw_line.split('#', 1)[0].strip()
                if stripped.startswith('['):
                    if cur_path is not None and cur_enabled is not None:
                        if not cur_enabled:
                            disabled_paths.add(cur_path)
                        else:
                            disabled_paths.discard(cur_path)
                    cur_path, cur_enabled, cur_plugin, cur_project = None, None, None, None
                    header = stripped.strip('[]').strip()
                    if header.startswith('plugins.'):
                        cur_plugin = header[len('plugins.'):].strip().strip('"').strip("'")
                        enabled_plugins.setdefault(cur_plugin, True)
                    elif header.startswith('projects.'):
                        raw_proj = header[len('projects.'):].strip().strip('"').strip("'")
                        cur_project = str(pathlib.Path(raw_proj).resolve())
                elif cur_plugin is not None and stripped.startswith('enabled') and '=' in stripped:
                    val = stripped.split('=', 1)[1].strip()
                    enabled_plugins[cur_plugin] = (val == 'true')
                elif cur_project is not None and stripped.startswith('trust_level') and '=' in stripped:
                    val = stripped.split('=', 1)[1].strip().strip('"').strip("'")
                    trusted_projects[cur_project] = (val == 'trusted')
                elif stripped.startswith('path') and '=' in stripped:
                    val = stripped.split('=', 1)[1].strip().strip('"').strip("'")
                    cur_path = str(pathlib.Path(val).resolve())
                elif stripped.startswith('enabled') and '=' in stripped:
                    val = stripped.split('=', 1)[1].strip()
                    cur_enabled = (val == 'true')
            if cur_path is not None and cur_enabled is not None:
                if not cur_enabled:
                    disabled_paths.add(cur_path)
                else:
                    disabled_paths.discard(cur_path)
        resolved_cwd = str(cwd_path.resolve())
        if trusted_projects.get(resolved_cwd) and (cwd_path / '.codex/config.toml').is_file():
            cur_plugin = None
            for raw_line in (cwd_path / '.codex/config.toml').read_text().splitlines():
                stripped = raw_line.split('#', 1)[0].strip()
                if stripped.startswith('['):
                    header = stripped.strip('[]').strip()
                    cur_plugin = header[len('plugins.'):].strip().strip('"').strip("'") if header.startswith('plugins.') else None
                    if cur_plugin is not None:
                        enabled_plugins.setdefault(cur_plugin, True)
                elif cur_plugin is not None and stripped.startswith('enabled') and '=' in stripped:
                    val = stripped.split('=', 1)[1].strip()
                    enabled_plugins[cur_plugin] = (val == 'true')
        def parse_skill_name(md_path, default_slug):
            lines = md_path.read_text(encoding='utf-8').lstrip('\ufeff').splitlines()
            if not lines or lines[0].strip() != '---':
                return default_slug
            for ln in lines[1:]:
                if ln.strip() == '---':
                    break
                if ln.startswith((' ', '\t')) or ':' not in ln:
                    continue
                k, rest = ln.split(':', 1)
                if k.strip().strip('"').strip("'") != 'name':
                    continue
                raw = rest.strip()
                while raw.startswith('&'):
                    parts = raw.split(None, 1)
                    raw = parts[1].strip() if len(parts) > 1 else ''
                if not raw or raw.startswith('#'):
                    return default_slug
                if raw.startswith('"') and '"' in raw[1:]:
                    val = raw[1:raw.index('"', 1)].strip()
                    return val or default_slug
                if raw.startswith("'") and "'" in raw[1:]:
                    val = raw[1:raw.index("'", 1)].strip()
                    return val or default_slug
                for idx, ch in enumerate(raw):
                    if ch == '#' and (idx == 0 or raw[idx - 1] in (' ', '\t')):
                        raw = raw[:idx].rstrip(' \t')
                        break
                return default_slug if raw in ('', '~', 'null', 'Null', 'NULL') else raw
            return default_slug
        for skills_root in skill_roots:
            if skills_root.is_dir():
                for child in sorted(skills_root.iterdir()):
                    skill_md = child / 'SKILL.md'
                    if skill_md.is_file():
                        resolved_md = str(skill_md.resolve())
                        is_enabled = resolved_md not in disabled_paths
                        parsed_name = parse_skill_name(skill_md, child.name)
                        if any(s['name'] == parsed_name and s['enabled'] for s in skills):
                            continue
                        skills.append({
                            'name': parsed_name,
                            'description': f'Discovered skill {parsed_name}',
                            'path': resolved_md,
                            'scope': 'user' if skills_root.parent != cwd_path else 'repo',
                            'enabled': is_enabled,
                        })
        if effective_codex_home:
            for plugin_id, is_plugin_enabled in sorted(enabled_plugins.items()):
                if not is_plugin_enabled or '@' not in plugin_id:
                    continue
                plugin_name, marketplace = plugin_id.split('@', 1)
                plugin_dir = effective_codex_home / 'plugins/cache' / marketplace / plugin_name
                if not plugin_dir.is_dir():
                    continue
                ver_dirs = sorted(d for d in plugin_dir.iterdir() if d.is_dir() and not d.name.startswith('.'))
                if not ver_dirs:
                    continue
                active_dir = ver_dirs[-1]
                manifest_file = active_dir / '.codex-plugin/plugin.json'
                ns = json.loads(manifest_file.read_text()).get('name', plugin_name) if manifest_file.is_file() else plugin_name
                p_skills = active_dir / 'skills'
                if p_skills.is_dir():
                    for child in sorted(p_skills.iterdir()):
                        skill_md = child / 'SKILL.md'
                        if skill_md.is_file():
                            resolved_md = str(skill_md.resolve())
                            is_enabled = resolved_md not in disabled_paths
                            full_name = f'{ns}:{parse_skill_name(skill_md, child.name)}'
                            if any(s['name'] == full_name and s['enabled'] for s in skills):
                                continue
                            skills.append({
                                'name': full_name,
                                'pluginId': plugin_id,
                                'description': f'Discovered plugin skill {full_name}',
                                'path': resolved_md,
                                'scope': 'user',
                                'enabled': is_enabled,
                            })
        reply(value, {'data': [{'cwd': str(cwd_path), 'skills': skills, 'errors': []}]})
    elif method == 'thread/fork' or (method == 'thread/resume' and params['threadId'].startswith('side-thread-')):
        if 'sandbox' in params:
            sandbox, approval = {
                'read-only': ('readOnly', 'never'),
                'workspace-write': ('workspaceWrite', 'on-request'),
                'danger-full-access': ('dangerFullAccess', 'never'),
            }[params['sandbox']]
            assert params['approvalPolicy'] == approval
        else:
            assert 'approvalPolicy' not in params
            sandbox, approval = ('workspaceWrite', 'on-request')
        assert 'inherited messages' in params['developerInstructions']
        check_provider = pathlib.Path('check-side-provider-resume').exists()
        source = params['threadId']
        provider = params.get('modelProvider')
        from_side = source.startswith('side-thread-')
        if check_provider and from_side:
            saved_provider = json.loads(pathlib.Path(f'{source}.fixture-provider').read_text())
            if method == 'thread/resume' and saved_provider != provider:
                emit({'id': value['id'], 'error': {'code': -32600, 'data': {'type': 'modelProviderNotConfigured'}}})
                continue
        parent_thread = thread
        replacing_side = check_provider and from_side and method == 'thread/fork'
        if method == 'thread/fork':
            if replacing_side:
                parent_thread = source
            assert source == parent_thread and params['excludeTurns']
            if pathlib.Path('fail-side-initialization').exists():
                sys.exit(0)
        thread = f'side-thread-{os.getpid()}' if method == 'thread/fork' else source
        if check_provider and method == 'thread/fork':
            pathlib.Path(f'{thread}.fixture-provider').write_text(json.dumps(provider))
        if method == 'thread/resume' and pathlib.Path('hold-side-resume').exists():
            pathlib.Path('side-resume-entered').touch()
            deadline = time.monotonic() + 10
            while not pathlib.Path('release-side-resume').exists():
                assert time.monotonic() < deadline, 'side resume was not released'
                time.sleep(.01)
        if method == 'thread/resume' and pathlib.Path('side-open-detached-writer').exists():
            assert sandbox == 'dangerFullAccess'
            pathlib.Path('side-open-detached-writer').unlink()
            launch_detached_writer()
        reply(value, {'thread': {'id': thread, 'forkedFromId': parent_thread},
                      'sandbox': {'type': sandbox}, 'approvalPolicy': approval})
        if replacing_side:
            emit({'method': 'thread/name/updated', 'params': {'threadId': thread,
                  'threadName': 'Provider fixture-old / fixture-new'}})
    elif method in ('thread/start', 'thread/resume'):
        if params.get('ephemeral'):
            expected_env = pathlib.Path('title-environment.json')
            if expected_env.exists():
                for key, expected in json.loads(expected_env.read_text()).items():
                    assert os.environ.get(key) == expected
            assert params['sandbox'] == 'read-only'
            assert params['config']['features.shell_tool'] is False
            assert params['config']['features.plugins'] is False
            assert params['config']['notify'] == []
            assert params['config']['features.stable_environment_tools'] is False
            assert params['config']['features.sleep_tool'] is False
            assert params['environments'] == [] and params['dynamicTools'] == []
            assert params['developerInstructions'] == ''
            title_only = True
            title_provider = params['modelProvider']
            auxiliary_model = params.get('model')
            thread = 'codex-title-thread'
            reply(value, {'thread': {'id': thread, 'ephemeral': True}, 'sandbox': {'type': 'readOnly'}})
            continue
        assert 'model_backend_variant' not in params.get('config', {}), params
        if 'developerInstructions' in params:
            assert params['developerInstructions'].startswith('NATIVE_CODEX_INSTRUCTIONS\n\nContinue')
        if method == 'thread/resume':
            assert params['threadId'] == thread and params['excludeTurns'] is True
            assert pathlib.Path('codex-inputs').exists()
        with pathlib.Path('codex-opens').open('a') as f:
            f.write(json.dumps({'method': method, 'params': params, 'pid': os.getpid()}) + '\n')
        reply(value, {'thread': {'id': thread}})
    elif method == 'thread/name/set':
        notify('thread/name/updated', {'threadName': params['name']})
        reply(value, {})
    elif method == 'thread/compact/start':
        assert params['threadId'] == thread
        count += 1
        turn = 'turn-' + str(count)
        with pathlib.Path('codex-inputs').open('a') as f:
            f.write(json.dumps({'prompt': '/compact', 'params': params, 'pid': os.getpid()}) + '\n')
        notify('turn/started', {'turn': {'id': turn, 'status': 'inProgress'}})
        reply(value, {})
        notify('item/completed', {'item': {'id': 'compact-' + turn, 'type': 'contextCompaction'}})
        notify('thread/compacted', {})
        complete()
    elif method == 'review/start':
        assert params['threadId'] == thread and params.get('delivery') == 'inline'
        count += 1
        turn = 'turn-' + str(count)
        with pathlib.Path('codex-inputs').open('a') as f:
            f.write(json.dumps({'prompt': '/review', 'params': params, 'pid': os.getpid()}) + '\n')
        notify('turn/started', {'turn': {'id': turn, 'status': 'inProgress'}})
        reply(value, {'turn': {'id': turn, 'status': 'inProgress'}, 'reviewThreadId': thread})
        notify('item/started', {'item': {'id': 'review-' + turn, 'type': 'enteredReviewMode', 'review': 'current changes'}})
        notify('item/completed', {'item': {'id': 'review-' + turn, 'type': 'exitedReviewMode',
                                          'review': 'CODEX_REVIEW:' + json.dumps(params['target'], sort_keys=True, ensure_ascii=False)}})
        complete()
    elif method == 'turn/start':
        if title_only:
            assert params['threadId'] == thread
            description = params['input'][0]['text']
            if params['outputSchema']['required'] == ['suggestion']:
                with pathlib.Path('prediction-inputs').open('a') as f:
                    f.write(json.dumps({'description': description, 'pid':os.getpid(), 'provider':title_provider, 'model':auxiliary_model, 'effort':params.get('effort')})+'\n')
                turn = 'prediction-turn'
                notify('turn/started', {'turn':{'id':turn,'status':'inProgress'}})
                reply(value, {'turn':{'id':turn,'status':'inProgress'}})
                if 'prediction-held' in description:
                    # Written after the request/turn handshake: tests can prove
                    # both execution permits are occupied, not infer spawn order.
                    pathlib.Path('prediction-active').touch()
                    deadline=time.monotonic()+40
                    while not pathlib.Path('prediction-release').exists() and time.monotonic()<deadline:time.sleep(.02)
                if 'prediction-tools' in description:
                    emit({'id':'unsafe','method':'item/commandExecution/requestApproval','params':{'threadId':thread,'turnId':turn,'command':'PREDICTION_UNSAFE'}})
                else:
                    text(json.dumps({'suggestion':None if 'prediction-none' in description else '运行测试并检查结果'},ensure_ascii=False))
                    complete()
                continue
            assert params['outputSchema']['required'] == ['title']
            with pathlib.Path('codex-title-inputs').open('a') as f:
                f.write(json.dumps({'description': description, 'pid': os.getpid(), 'provider': title_provider, 'effort': params.get('effort')}) + '\n')
            turn = 'title-turn'
            early_title = 'native-auto-title-early' in description
            if not early_title:
                notify('turn/started', {'turn': {'id': turn, 'status': 'inProgress'}})
                reply(value, {'turn': {'id': turn, 'status': 'inProgress'}})
            if 'native-auto-title-held' in description:
                deadline = time.monotonic() + 10
                while not pathlib.Path('title-release').exists() and time.monotonic() < deadline:
                    time.sleep(.02)
            if 'native-auto-title-failed' in description:
                pathlib.Path('title-response').write_text('sent')
                complete('failed')
            else:
                title = (
                    ''
                    if 'native-auto-title-empty' in description
                    else 'Side generated title'
                    if 'native-auto-title-side' in description
                    else '修复附件拖入失败'
                )
                # Unrelated output must not become a title.
                notify('item/completed', {'threadId': 'other', 'item': {'id': 'bad', 'type': 'agentMessage', 'text': '{"title":"wrong"}'}})
                text(json.dumps({'title': title}, ensure_ascii=False))
                pathlib.Path('title-response').write_text('sent')
                complete()
            if early_title:
                reply(value, {'turn': {'id': turn, 'status': 'completed'}})
            continue
        assert 'modelProvider' not in params and 'modelBackendVariant' not in params, params
        assert params['threadId'] == thread
        assert params.get('model') in (None, 'codex-test', 'custom-codex')
        count += 1
        turn = 'turn-' + str(count)
        skill_item = params['input'][0] if params['input'][0]['type'] == 'skill' else None
        prompt = params['input'][1]['text'] if skill_item else params['input'][0]['text']
        turn_prompt = prompt
        if prompt in ('native-provider-selection-drift', 'native-provider-endpoint-drift', 'native-provider-openai-base-url-drift'):
            config_file = pathlib.Path('codex-native-config.json')
            changed = json.loads(config_file.read_text())
            if prompt.endswith('selection-drift'):
                changed['model_provider'] = 'second'
            elif prompt == 'native-provider-openai-base-url-drift':
                changed['openai_base_url'] = 'http://localhost:9999/v1'
            else:
                changed['model_providers']['first']['base_url'] = 'http://localhost:9999/v1'
            config_file.write_text(json.dumps(changed))
        with pathlib.Path('codex-inputs').open('a') as f:
            f.write(json.dumps({'prompt': prompt, 'params': params, 'pid': os.getpid()}) + '\n')
        notify('turn/started', {'turn': {'id': turn, 'status': 'inProgress'}})
        reply(value, {'turn': {'id': turn, 'status': 'inProgress'}})
        if skill_item is not None:
            notify('item/completed', {'item': {'id': 'user-' + turn, 'type': 'userMessage', 'content': params['input']}})
            text(f"CODEX:SKILL:{skill_item['name']}:{prompt}")
            complete()
            continue
        if prompt == 'eof':
            sys.exit(0)
        if prompt == 'custom-environment':
            text(json.dumps({'pid':os.getpid(), **{name:os.environ.get(name) for name in ['HTTP_PROXY','HTTPS_PROXY','NO_PROXY','LATTE_TEST_LITERAL','LATTE_TEST_EMPTY','LATTE_TEST_SECRET']}}))
            complete()
        elif prompt == 'failed':
            complete('failed')
        elif prompt == 'wait':
            text('WAITING')
        elif prompt == 'subtask':
            notify('item/started', {'item': {'id': 'agent-activity', 'type': 'subAgentActivity',
                                             'agentThreadId': 'child', 'kind': 'started'}})
            notify('item/started', {'item': {'id': 'agent-tool', 'type': 'collabAgentToolCall', 'tool': 'spawnAgent',
                                             'receiverThreadIds': ['child'],
                                             'agentsStates': {'child': {'status': 'running'}},
                                             'status': 'inProgress'}})
            text('SUBTASK_RUNNING')
        elif prompt == 'background-command':
            # A resumable command: it keeps running natively after the turn
            # ends. The real exit only arrives when a later turn solicits it.
            notify('item/started', {'item': {'id': 'bg-cmd', 'type': 'commandExecution', 'command': 'sleep 300',
                                             'cwd': os.getcwd(), 'status': 'inProgress', 'processId': '91'}})
            text('LONG_COMMAND_RUNNING')
            complete()
        elif prompt == 'side-background-write':
            notify('item/started', {'item': {'id': 'side-writer', 'type': 'commandExecution',
                                             'command': 'write after signal', 'cwd': os.getcwd(),
                                             'status': 'inProgress', 'processId': '92'}})
            origin_turn = turn
            complete()
            def write_after_signal():
                deadline = time.monotonic() + 15
                while not pathlib.Path('release-side-writer').exists():
                    if time.monotonic() >= deadline:
                        return
                    time.sleep(.02)
                pathlib.Path('shared.txt').write_text('side edit\n')
                notify('item/completed', {'turnId': origin_turn, 'item': {
                    'id': 'side-writer', 'type': 'commandExecution', 'command': 'write after signal',
                    'cwd': os.getcwd(), 'status': 'completed', 'exitCode': 0, 'processId': '92'}})
            threading.Thread(target=write_after_signal, daemon=True).start()
        elif prompt in ('side-foreground-write', 'side-foreground-write-nested', 'main-foreground-write'):
            path = 'sub/shared.txt' if prompt == 'side-foreground-write-nested' else 'shared.txt'
            content = 'main edit\n' if prompt == 'main-foreground-write' else 'side edit\n'
            pathlib.Path(path).write_text(content)
            complete()
        elif prompt == 'side-cross-project-write':
            assert thread.startswith('side-thread-') and sandbox == 'dangerFullAccess'
            pathlib.Path('../main-project/shared.txt').write_text('side edit\n')
            complete()
        elif prompt == 'release-background-command':
            # The unsolicited exit is tied to the ORIGINAL turn id; params
            # override the notify() turn so the guarded idle channel accepts it.
            notify('item/completed', {'turnId': 'turn-1',
                                      'item': {'id': 'bg-cmd', 'type': 'commandExecution', 'command': 'sleep 300',
                                               'cwd': os.getcwd(), 'status': 'completed', 'exitCode': 0,
                                               'processId': '91', 'aggregatedOutput': 'bg-done'}})
            text('BACKGROUND_RELEASED')
            complete()
        elif prompt in ('approval', 'approval-then-main-write', 'side-detached-writer', 'side-detached-writer-complete', 'question'):
            if prompt.startswith('side-detached-writer'):
                assert thread.startswith('side-thread-') and sandbox == 'dangerFullAccess'
                worker = launch_detached_writer()
                if prompt == 'side-detached-writer-complete':
                    notify('item/completed', {'item': {'id': 'side-launcher', 'type': 'commandExecution',
                        'command': 'launch detached worker', 'cwd': os.getcwd(), 'status': 'completed',
                        'exitCode': 0}})
                    complete()
                    continue
                notify('item/started', {'item': {'id': 'side-worker', 'type': 'commandExecution',
                                                 'command': 'background worker', 'cwd': os.getcwd(),
                                                 'status': 'inProgress', 'processId': str(worker.pid)}})
            waiting = 'question' if prompt == 'question' else 'approval'
            if waiting == 'approval':
                emit({'id': 73, 'method': 'item/commandExecution/requestApproval', 'params': {'threadId': thread, 'turnId': turn, 'itemId': 'bash', 'command': 'echo approved', 'cwd': os.getcwd()}})
            else:
                emit({'id': 'ask', 'method': 'item/tool/requestUserInput', 'params': {'threadId': thread, 'turnId': turn, 'itemId': 'question', 'questions': [{'id': 'q', 'header': 'Pick', 'question': 'Choose one', 'options': [{'label': 'A', 'description': 'first'}, {'label': 'B', 'description': 'second'}]}]}})
        else:
            notify('item/reasoning/textDelta', {'itemId': 'thinking', 'delta': 'DO_NOT_PERSIST_REASONING'})
            notify('item/completed', {'item': {'id': 'bash', 'type': 'commandExecution', 'command': 'echo fixture', 'cwd': os.getcwd(), 'status': 'completed', 'exitCode': 0, 'aggregatedOutput': 'fixture'}})
            text(os.environ['LATTE_WORK_CODEX_PROVIDER_TOKEN'] if prompt == 'credential' else 'CODEX:' + prompt)
            complete()
    elif method == 'turn/steer':
        assert params['threadId'] == thread and params['expectedTurnId'] == turn
        skill_item = params['input'][0] if params['input'][0]['type'] == 'skill' else None
        extra = params['input'][1]['text'] if skill_item else params['input'][0]['text']
        if extra == 'reject-steer':
            emit({'id': value['id'], 'error': {'code': -32602, 'message': 'steering rejected'}})
        else:
            reply(value, {'turnId': turn})
            if skill_item is not None:
                notify('item/completed', {'item': {'id': 'user-steer-' + turn, 'type': 'userMessage', 'content': params['input']}})
                text(f"STEER:SKILL:{skill_item['name']}:{extra}")
            else:
                text('STEER:' + extra)
            if extra == 'hold-steer-interruptible':
                pathlib.Path('steer-completion-held').touch()
                continue
            if extra == 'hold-steer':
                # The flushed ack/text precede completion, so tests can observe
                # a real native handoff without inferring it from elapsed time.
                pathlib.Path('steer-completion-held').touch()
                deadline = time.monotonic() + 15
                while not pathlib.Path('steer-completion-release').exists():
                    assert time.monotonic() < deadline, 'steer completion was not released'
                    time.sleep(.01)
            complete()
    elif method == 'turn/interrupt':
        pathlib.Path('codex-interrupted').write_text('interrupt')
        assert params['turnId'] == turn
        if turn_prompt == 'subtask':
            notify('item/completed', {'item': {'id': 'agent-activity', 'type': 'subAgentActivity',
                                               'agentThreadId': 'child', 'kind': 'completed'}})
            notify('item/completed', {'item': {'id': 'agent-tool', 'type': 'collabAgentToolCall', 'tool': 'spawnAgent',
                                               'receiverThreadIds': ['child'],
                                               'agentsStates': {'child': {'status': 'interrupted'}},
                                               'status': 'interrupted'}})
        complete('interrupted')
        reply(value, {})
    elif method is None and waiting:
        if waiting == 'approval':
            assert value['id'] == 73 and value['result']['decision'] in ('accept', 'decline')
            if turn_prompt == 'approval-then-main-write' and value['result']['decision'] == 'accept':
                pathlib.Path('shared.txt').write_text('main edit\n')
            text('APPROVED' if value['result']['decision'] == 'accept' else 'DENIED')
        else:
            assert value['id'] == 'ask'
            text('ANSWER:' + json.dumps(value['result']['answers']))
        waiting = None
        complete()
    else:
        raise AssertionError(value)
