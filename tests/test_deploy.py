import importlib.util
from pathlib import Path
import tempfile
import unittest
import hashlib

spec = importlib.util.spec_from_file_location('deploy', Path(__file__).parents[1] / 'deploy/github/deploy.py')
deploy = importlib.util.module_from_spec(spec)
spec.loader.exec_module(deploy)

storage_spec = importlib.util.spec_from_file_location(
    'storage_maintenance', Path(__file__).parents[1] / 'deploy/github/storage-maintenance.py')
storage_maintenance = importlib.util.module_from_spec(storage_spec)
storage_spec.loader.exec_module(storage_maintenance)


class StorageMaintenanceTests(unittest.TestCase):
    def test_retains_three_distinct_revisions_latest_and_all_container_images(self):
        revisions = [(f'image-{i}', f'{i:040x}') for i in range(1, 8)]
        aliases = [('image-1', 'a' * 40), ('image-6', 'latest'), ('image-7', 'manual')]
        images = [aliases[0], *revisions, *aliases[1:]]
        self.assertEqual(
            storage_maintenance.old_web_tags(images, ['image-5']),
            [f'{4:040x}', f'{7:040x}'],
        )


class DeploymentPlanTests(unittest.TestCase):
    def test_web_change_keeps_database_services_running(self):
        self.assertEqual(deploy.plan(['app/pages/index.vue']),
                         {'web': True, 'backend': False, 'stack': False, 'proxy': False, 'restart': []})

    def test_rust_change_rebuilds_backend_only(self):
        self.assertEqual(deploy.plan(['backend/src/main.rs']),
                         {'web': False, 'backend': True, 'stack': False, 'proxy': False, 'restart': []})

    def test_native_and_documentation_changes_do_not_rebuild_web(self):
        self.assertEqual(deploy.plan(['README.md', 'src-tauri/src/native_notifications.rs',
                                     'scripts/android.mjs', '.github/workflows/deploy.yml']),
                         {'web': False, 'backend': False, 'stack': False, 'proxy': False, 'restart': []})

    def test_configuration_and_gateway_changes_select_required_services(self):
        self.assertTrue(deploy.plan(['docker-compose.server.yml'])['stack'])
        self.assertTrue(deploy.plan(['deploy/windows-server/ollama-cpu.Dockerfile'])['stack'])
        self.assertEqual(deploy.plan(['supabase/volumes/api/kong.yml'])['restart'], ['api-gw'])
        self.assertTrue(deploy.plan(['deploy/windows-server/Caddyfile'])['proxy'])
        self.assertTrue(deploy.plan(['scripts/finance-report.py'])['web'])
        self.assertTrue(deploy.plan(['scripts/finance-report.py'])['backend'])
        self.assertTrue(deploy.plan(['scripts/templates/estimate-layout.json'])['backend'])
        self.assertTrue(deploy.plan(['deploy/web/Caddyfile'])['web'])
        self.assertTrue(deploy.plan(['scripts/prepare-static-web.mjs'])['web'])
        self.assertTrue(deploy.plan(['backend/src/bin/magnat-metrics.rs'])['backend'])

    def test_changed_or_deleted_applied_migration_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            first = root / '001_test.sql'
            first.write_text('select 1;')
            applied = {first.name: hashlib.sha256(first.read_bytes()).hexdigest()}
            (root / '002_next.sql').write_text('select 2;')
            self.assertEqual(deploy.validate_migrations(applied, root), ['002_next.sql'])
            first.write_text('select 3;')
            with self.assertRaises(RuntimeError):
                deploy.validate_migrations(applied, root)
            first.unlink()
            with self.assertRaises(RuntimeError):
                deploy.validate_migrations(applied, root)

    def test_runner_environment_cannot_control_git_or_docker(self):
        self.assertNotIn('DOCKER_HOST', deploy.ENV)
        self.assertNotIn('PYTHONPATH', deploy.ENV)
        self.assertEqual(deploy.ENV['GIT_CONFIG_GLOBAL'], '/dev/null')
        self.assertIn('supabase/.env', deploy.EXCLUDES)
        self.assertIn('supabase/volumes/storage/', deploy.EXCLUDES)


if __name__ == '__main__':
    unittest.main()
