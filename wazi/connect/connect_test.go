package main

import (
	"encoding/json"
	"path/filepath"
	"testing"
)

func TestStringifyArgs(t *testing.T) {
	got, err := stringifyArgs(map[string]any{
		"repository": "owner/repo",
		"number":     json.Number("42"),
	})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if got["repository"] != "owner/repo" || got["number"] != "42" {
		t.Fatalf("unexpected result: %#v", got)
	}
	if _, err := stringifyArgs(map[string]any{"bad": true}); err == nil {
		t.Fatal("expected error for boolean argument")
	}
}

func TestValidRemoteURL(t *testing.T) {
	for _, ok := range []string{
		"https://mcp.notion.com/mcp",
		"https://example.org/v1/mcp",
	} {
		if !validRemoteURL(ok) {
			t.Fatalf("expected valid URL: %s", ok)
		}
	}
	for _, bad := range []string{
		"http://mcp.notion.com/mcp",
		"https://user:pass@mcp.notion.com/mcp",
		"https://mcp.notion.com/mcp?a=1",
		"https://mcp.notion.com:8443/mcp",
		"https://127.0.0.1/mcp",
	} {
		if validRemoteURL(bad) {
			t.Fatalf("expected invalid URL: %s", bad)
		}
	}
}

func TestNumberRegexRejectsZero(t *testing.T) {
	if number.MatchString("0") {
		t.Fatal("expected pull number 0 to be rejected")
	}
	if number.MatchString("01") {
		t.Fatal("expected leading zero to be rejected")
	}
	if !number.MatchString("1") || !number.MatchString("12345") {
		t.Fatal("expected positive integers to match")
	}
}

func TestAcquireFileLock(t *testing.T) {
	lockPath := filepath.Join(t.TempDir(), "links.dat.lock")
	unlock, err := acquireFileLock(lockPath)
	if err != nil {
		t.Fatalf("acquireFileLock failed: %v", err)
	}
	unlock()
	unlock2, err := acquireFileLock(lockPath)
	if err != nil {
		t.Fatalf("re-acquireFileLock failed: %v", err)
	}
	unlock2()
}
