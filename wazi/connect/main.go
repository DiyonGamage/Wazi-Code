// Wazi Connect. The management listener never receives model requests.
// Actual tools run on stdin/stdout under OpenCode's MCP client.
package main

import (
	"bufio"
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
func update(fn func(*State)) error {
	lock.Lock()
	defer lock.Unlock()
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
	tmp.Close()
	if e != nil {
		return e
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
func register() error {
	_, e := run("opencode-cli.exe", "mcp", "add", "--global", "wazi_connect", "--", exe, "serve")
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
func result(id any, r any) {
	json.NewEncoder(os.Stdout).Encode(M{"jsonrpc": "2.0", "id": id, "result": r})
}
func serve() {
	scan := bufio.NewScanner(os.Stdin)
	scan.Buffer(make([]byte, 65536), 2<<20)
	for scan.Scan() {
		var q struct {
			ID     any
			Method string
			Params struct {
				ProtocolVersion string
				Name            string
				Arguments       map[string]string
			}
		}
		if e := json.Unmarshal(scan.Bytes(), &q); e != nil {
			json.NewEncoder(os.Stdout).Encode(M{"jsonrpc": "2.0", "id": q.ID, "error": M{"code": -32602, "message": "Invalid parameters. Use strings."}})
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
			out, e := call(q.Params.Name, q.Params.Arguments)
			if e != nil {
				out = e.Error()
			}
			result(q.ID, M{"isError": e != nil, "content": []M{{"type": "text", "text": out}}})
		default:
			json.NewEncoder(os.Stdout).Encode(M{"jsonrpc": "2.0", "id": q.ID, "error": M{"code": -32601, "message": "Unknown method"}})
		}
	}
}
func get(url, token string) ([]byte, error) {
	req, e := http.NewRequest("GET", url, nil)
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
