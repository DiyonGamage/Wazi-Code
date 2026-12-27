// Wazi Connect. The management listener never receives model requests.
// Actual tools run on stdin/stdout under OpenCode's MCP client.
package main

import (
	"bufio"
	"bytes"
	"context"
	"crypto/rand"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"time"
)

type M = map[string]any

var exe, _ = os.Executable()
var base = filepath.Dir(exe)
var root = configRoot()
var file = filepath.Join(root, "links.dat")
var client = &http.Client{Timeout: 22 * time.Second, CheckRedirect: func(_ *http.Request, _ []*http.Request) error { return http.ErrUseLastResponse }}
var lock sync.Mutex

type Account struct {
	Refresh string
	Login   string
	Grants  map[string]string
}
type State struct {
	ID, Secret string
	Accounts   map[string]Account
	Remote     map[string]string
}

func read() (State, error) {
	var s State
	b, e := os.ReadFile(file)
	if e == nil {
		b, e = protect(b, true)
		if e == nil {
			e = json.Unmarshal(b, &s)
		}
	} else if os.IsNotExist(e) {
		e = nil
	}
	if s.Accounts == nil {
		s.Accounts = map[string]Account{}
	}
	if s.Remote == nil {
		s.Remote = map[string]string{}
	}
	if e != nil {
		return s, errors.New("Cannot unlock saved connections. Open Wazi under your original Windows login.")
	}
	return s, nil
}
func acquireFileLock(lockPath string) (func(), error) {
	deadline := time.Now().Add(8 * time.Second)
	for {
		f, err := os.OpenFile(lockPath, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
		if err == nil {
			_ = f.Close()
			return func() { _ = os.Remove(lockPath) }, nil
		}
		if !os.IsExist(err) {
			return nil, err
		}
		if info, statErr := os.Stat(lockPath); statErr == nil && time.Since(info.ModTime()) > 15*time.Second {
			_ = os.Remove(lockPath)
			continue
		}
		if time.Now().After(deadline) {
			return nil, errors.New("Saved connections are busy. Try again in a moment.")
		}
		time.Sleep(25 * time.Millisecond)
	}
}

func update(fn func(*State)) error {
	lock.Lock()
	defer lock.Unlock()
	unlockFile, e := acquireFileLock(file + ".lock")
	if e != nil {
		return e
	}
	defer unlockFile()
	s, e := read()
	if e != nil {
		return e
	}
	fn(&s)
	b, e := json.Marshal(s)
	if e != nil {
		return e
	}
	b, e = protect(b, false)
	if e != nil {
		return e
	}
	tmp, e := os.CreateTemp(root, "save")
	if e != nil {
		return e
	}
	defer os.Remove(tmp.Name())
	_, e = tmp.Write(b)
	closeErr := tmp.Close()
	if e != nil {
		return e
	}
	if closeErr != nil {
		return closeErr
	}
	return os.Rename(tmp.Name(), file)
}
func nonce() string {
	b := make([]byte, 32)
	if _, e := rand.Read(b); e != nil {
		panic(e)
	}
	return base64.RawURLEncoding.EncodeToString(b)
}
func cmd(name string, args ...string) (*exec.Cmd, context.CancelFunc) {
	ctx, cancel := context.WithTimeout(context.Background(), 4*time.Minute)
	c := exec.CommandContext(ctx, filepath.Join(base, name), args...)
	hide(c)
	c.Dir = root
	for _, v := range os.Environ() {
		k, _, _ := strings.Cut(v, "=")
		switch strings.ToUpper(k) {
		case "GH_TOKEN", "GITHUB_TOKEN", "GH_HOST", "GH_DEBUG", "GH_BROWSER", "BROWSER", "GH_CONFIG_DIR", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN", "OPENCODE_SERVER_PASSWORD", "OPENCODE_SERVER_URL":
			continue
		}
		c.Env = append(c.Env, v)
	}
	c.Env = append(c.Env, "GH_NO_UPDATE_NOTIFIER=1", "NO_COLOR=1")
	return c, cancel
}
func run(name string, args ...string) (string, error) {
	c, cancel := cmd(name, args...)
	defer cancel()
	b, e := c.Output()
	return strings.TrimSpace(string(b)), e
}
func cliExeName() string {
	if runtime.GOOS == "windows" {
		return "opencode-cli.exe"
	}
	return "opencode-cli"
}

func register() error {
	_, e := run(cliExeName(), "mcp", "add", "--global", "wazi_connect", "--", exe, "serve")
	if e != nil {
		return errors.New("OpenCode could not add wazi_connect. Check global MCP settings and the extracted folder.")
	}
	return nil
}
func main() {
	if root == "" {
		return
	}
	if err := os.MkdirAll(root, 0700); err != nil {
		notice("Wazi Connect", err.Error(), false)
		return
	}
	if len(os.Args) > 1 && os.Args[1] == "serve" {
		serve()
		return
	}
	if err := manage(); err != nil {
		notice("Wazi Connect", err.Error(), false)
	}
}
var outMu sync.Mutex

func writeJSON(v M) {
	outMu.Lock()
	defer outMu.Unlock()
	_ = json.NewEncoder(os.Stdout).Encode(v)
}

func result(id any, r any) {
	writeJSON(M{"jsonrpc": "2.0", "id": id, "result": r})
}

func stringifyArgs(raw map[string]any) (map[string]string, error) {
	if raw == nil {
		return nil, nil
	}
	out := make(map[string]string, len(raw))
	for k, v := range raw {
		switch val := v.(type) {
		case string:
			out[k] = val
		case json.Number:
			out[k] = val.String()
		default:
			return nil, errors.New("Invalid parameters. Use strings or numbers.")
		}
	}
	return out, nil
}

func serve() {
	scan := bufio.NewScanner(os.Stdin)
	scan.Buffer(make([]byte, 65536), 2<<20)
	var wg sync.WaitGroup
	defer wg.Wait()
	for scan.Scan() {
		var q struct {
			ID     any
			Method string
			Params struct {
				ProtocolVersion string
				Name            string
				Arguments       map[string]any
			}
		}
		dec := json.NewDecoder(bytes.NewReader(scan.Bytes()))
		dec.UseNumber()
		if e := dec.Decode(&q); e != nil {
			var probe struct{ ID any }
			_ = json.Unmarshal(scan.Bytes(), &probe)
			if probe.ID != nil || q.ID != nil {
				id := probe.ID
				if id == nil {
					id = q.ID
				}
				writeJSON(M{"jsonrpc": "2.0", "id": id, "error": M{"code": -32700, "message": "Parse error"}})
			}
			continue
		}
		if q.ID == nil {
			continue
		}
		switch q.Method {
		case "initialize":
			v := q.Params.ProtocolVersion
			if v == "" {
				v = "2025-03-26"
			}
			result(q.ID, M{"protocolVersion": v, "capabilities": M{"tools": M{}}, "serverInfo": M{"name": "Wazi Connect", "version": "0.5.0"}})
		case "ping":
			result(q.ID, M{})
		case "tools/list":
			s, _ := read()
			list := []M{}
			for _, t := range catalog {
				a, ok := s.Accounts[t.App]
				if !ok || a.Grants[t.Name] == "off" {
					continue
				}
				props := M{}
				for _, f := range t.Fields {
					props[f] = M{"type": "string", "maxLength": 2048}
				}
				list = append(list, M{"name": t.Name, "description": t.Desc, "inputSchema": M{"type": "object", "properties": props, "additionalProperties": false, "required": append([]string{}, t.Fields...)}, "annotations": M{"readOnlyHint": true}})
			}
			result(q.ID, M{"tools": list})
		case "tools/call":
			args, e := stringifyArgs(q.Params.Arguments)
			if e != nil {
				writeJSON(M{"jsonrpc": "2.0", "id": q.ID, "error": M{"code": -32602, "message": e.Error()}})
				continue
			}
			id, name := q.ID, q.Params.Name
			wg.Add(1)
			go func() {
				defer wg.Done()
				out, err := call(name, args)
				if err != nil {
					out = err.Error()
				}
				result(id, M{"isError": err != nil, "content": []M{{"type": "text", "text": out}}})
			}()
		default:
			writeJSON(M{"jsonrpc": "2.0", "id": q.ID, "error": M{"code": -32601, "message": "Unknown method"}})
		}
	}
	if err := scan.Err(); err != nil {
		fmt.Fprintln(os.Stderr, "Wazi Connect input error:", err)
	}
}
func get(url, token string) ([]byte, error) {
	return getContext(context.Background(), url, token)
}
func getContext(ctx context.Context, url, token string) ([]byte, error) {
	req, e := http.NewRequestWithContext(ctx, "GET", url, nil)
	if e != nil {
		return nil, errors.New("Invalid request")
	}
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	resp, e := client.Do(req)
	if e != nil {
		return nil, errors.New("Service unreachable. Check your network.")
	}
	defer resp.Body.Close()
	if resp.StatusCode/100 != 2 {
		return nil, fmt.Errorf("Service returned HTTP %d. Check account access and API settings.", resp.StatusCode)
	}
	return io.ReadAll(io.LimitReader(resp.Body, 4<<20))
}
