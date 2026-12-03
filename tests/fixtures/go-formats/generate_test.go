package core

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"vsm/internal/config"
	"vsm/internal/logging"
	"vsm/internal/plugin"
)

func TestGenerateRustFormatFixtures(t *testing.T) {
	out := os.Getenv("VSM_FIXTURE_OUT")
	if out == "" {
		t.Skip("set VSM_FIXTURE_OUT to the fixture directory")
	}
	check := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	copyFixture := func(src string) {
		t.Helper()
		data, err := os.ReadFile(src)
		check(err)
		check(os.WriteFile(filepath.Join(out, filepath.Base(src)), data, 0o644))
	}

	root := t.TempDir()
	home := filepath.Join(root, "vsm-home")
	project := filepath.Join(root, "project")
	t.Setenv("VSM_HOME", home)
	t.Setenv("VSM_PROJECT_BOUNDARY", root)
	t.Setenv("VSM_LOG_LEVEL", "info")

	const tool, version = "format_fixture", "1.2.3"
	manifest := plugin.Manifest{
		Name:   tool,
		Notes:  "Go & Rust fixture",
		Source: plugin.ManifestSource{Type: "github-releases", Repo: "unused/metadata"},
		URL:    "https://example.com/{version}/{asset}?download=1&source=fixture",
		Assets: map[string]string{"linux/amd64": "linux.tar.gz", "windows/amd64": "windows.zip"},
		Checksums: map[string]string{
			"1.2.3/linux/amd64":   strings.Repeat("0123456789abcdef", 4),
			"1.2.3/windows/amd64": strings.Repeat("fedcba9876543210", 4),
		},
	}
	data, err := json.MarshalIndent(manifest, "", "  ")
	check(err)
	plugins := filepath.Join(home, "plugins")
	check(os.MkdirAll(plugins, 0o755))
	manifestPath := filepath.Join(plugins, tool+".json")
	check(os.WriteFile(manifestPath, append(data, '\n'), 0o644))
	plugin.ReloadExternalTools()
	check(os.MkdirAll(project, 0o755))
	workspacePath := filepath.Join(project, config.WorkspaceName)
	workspace := config.Workspace{Schema: 1, Tools: map[string]string{tool: version}}
	check(workspace.Save(workspacePath))
	_, err = CreateLock(project, []plugin.Target{{OS: "linux", Arch: "amd64"}, {OS: "windows", Arch: "amd64"}}, false, nil)
	check(err)
	copyFixture(manifestPath)
	copyFixture(workspacePath)
	copyFixture(filepath.Join(project, LockName))

	dest := filepath.Join(home, "installs", tool, version)
	target := filepath.Join(root, "external&store", tool, version)
	check(os.MkdirAll(target, 0o755))
	_, err = createReceipt(target, dest, target, tool, version)
	check(err)
	copyFixture(filepath.Join(filepath.Dir(dest), receiptName(version)))
	copyFixture(filepath.Join(target, installMarker))
	check(writeArtifactReceipt(target, plugin.Artifact{
		Version: version,
		URL:     "https://example.com/fixture.zip",
		SHA512:  strings.Repeat("0123456789abcdef", 8),
		Size:    12345,
		Format:  "zip",
	}))
	copyFixture(filepath.Join(target, artifactReceiptName))

	logging.Record("info", "fixture", "started", nil)
	logging.Record("warn", "fixture", "finished", logging.Fields{
		"message":   "Go <-> Rust & migration",
		"attempts":  2,
		"elapsed":   0.125,
		"cached":    false,
		"paths":     []string{"first", "second"},
		"api_token": "synthetic-fixture-value",
	})
	store, err := logging.Default()
	check(err)
	snapshot, err := store.Read(2, "")
	check(err)
	if len(snapshot.Entries) != 2 {
		t.Fatalf("expected two log events, got %d", len(snapshot.Entries))
	}
	copyFixture(filepath.Join(store.Directory(), "vsm.jsonl"))
}
