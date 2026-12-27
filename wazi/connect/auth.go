package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/url"
	"regexp"
	"strings"
	"sync"
	"time"
)

type Tokens struct {
	Access  string `json:"access_token"`
	Refresh string `json:"refresh_token"`
}

func exchange(s State, form url.Values) (Tokens, error) {
	form.Set("client_id", s.ID)
	form.Set("client_secret", s.Secret)
	var tok Tokens
	r, e := client.PostForm("https://oauth2.googleapis.com/token", form)
	if e != nil {
		return tok, errors.New("Google is unreachable.")
	}
	defer r.Body.Close()
	if r.StatusCode != 200 || json.NewDecoder(io.LimitReader(r.Body, 32768)).Decode(&tok) != nil || tok.Access == "" {
		return tok, errors.New("Google could not authorize access. Check the desktop client and reconnect.")
	}
	return tok, nil
}

var mu sync.Mutex
var login = map[string]Flow{}
var notes = map[string]string{}
var busy = map[string]bool{}
var code string

type Flow struct {
	App, Verifier, ClientID string
	Started                 time.Time
}

func note(app, msg string) { mu.Lock(); notes[app] = msg; mu.Unlock() }
func connectGoogle(app, raw string) (string, error) {
	s, e := read()
	if e != nil {
		return "", e
	}
	if raw != "" {
		var cfg struct {
			Installed struct {
				ID     string `json:"client_id"`
				Secret string `json:"client_secret"`
			}
		}
		if json.Unmarshal([]byte(raw), &cfg) != nil || !strings.HasSuffix(cfg.Installed.ID, ".apps.googleusercontent.com") || cfg.Installed.Secret == "" {
			return "", errors.New("Choose the JSON file for a Desktop app OAuth client.")
		}
		if s.ID != "" && s.ID != cfg.Installed.ID {
			for a := range scopes {
				if _, ok := s.Accounts[a]; ok {
					return "", errors.New("Disconnect your Google services before changing clients.")
				}
			}
		}
		s.ID = cfg.Installed.ID
		s.Secret = cfg.Installed.Secret
		if e = update(func(v *State) { v.ID = s.ID; v.Secret = s.Secret }); e != nil {
			return "", e
		}
	}
	if s.ID == "" {
		return "", errors.New("Choose a desktop client JSON first.")
	}
	state := nonce()
	v := nonce()
	hash := sha256.Sum256([]byte(v))
	mu.Lock()
	for k, flow := range login {
		if time.Since(flow.Started) > 10*time.Minute {
			delete(login, k)
		}
	}
	login[state] = Flow{app, v, s.ID, time.Now()}
	notes[app] = "Waiting for Google…"
	mu.Unlock()
	q := url.Values{"client_id": {s.ID}, "response_type": {"code"}, "redirect_uri": {origin + "/callback"}, "scope": {"https://www.googleapis.com/auth/" + scopes[app]}, "state": {state}, "access_type": {"offline"}, "prompt": {"consent select_account"}, "code_challenge_method": {"S256"}, "code_challenge": {base64.RawURLEncoding.EncodeToString(hash[:])}}
	return "https://accounts.google.com/o/oauth2/v2/auth?" + q.Encode(), nil
}
func callback(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	k := q.Get("state")
	mu.Lock()
	f, ok := login[k]
	delete(login, k)
	mu.Unlock()
	if !ok || time.Since(f.Started) > 10*time.Minute {
		http.Error(w, "Sign-in expired. Open Connectors again.", 400)
		return
	}
	s, e := read()
	if e != nil || s.ID != f.ClientID || q.Get("code") == "" {
		note(f.App, "Google sign-in canceled.")
		http.Error(w, "Sign-in canceled. Return to Connectors.", 400)
		return
	}
	tok, e := exchange(s, url.Values{"code": {q.Get("code")}, "code_verifier": {f.Verifier}, "redirect_uri": {origin + "/callback"}, "grant_type": {"authorization_code"}})
	if e == nil && tok.Refresh != "" {
		s.Accounts[f.App] = Account{Refresh: tok.Refresh, Login: "Google", Grants: map[string]string{}}
		e = check(s, f.App)
		if e == nil {
			e = link(f.App, s.Accounts[f.App])
		}
		if e == nil {
			w.Header().Set("Content-Type", "text/html; charset=utf-8")
			io.WriteString(w, "<title>Connected</title><main style='font:18px system-ui;margin:15vh auto;max-width:450px'><h2>Connected to Wazi</h2>You can close this tab and return to Connectors.</main>")
			return
		}
	}
	note(f.App, "Check the API is enabled and your account is a test user, then reconnect.")
	http.Error(w, "Access was not verified. Check Google API settings and return to Wazi.", 400)
}
func link(app string, a Account) error {
	// The CLI can start its transport as soon as the config watcher fires.
	// Commit first so the initial tools/list sees the account immediately.
	if e := update(func(s *State) { s.Accounts[app] = a }); e != nil {
		return e
	}
	if e := register(); e != nil {
		return errors.New("Account saved. Open Setup help and register this folder to enable tools.")
	}
	note(app, "Verified · Reload configuration in Wazi")
	return nil
}
func job(app string, fn func() error) error {
	mu.Lock()
	if busy[app] {
		mu.Unlock()
		return errors.New("A request is already running.")
	}
	busy[app] = true
	notes[app] = "Checking…"
	mu.Unlock()
	go func() {
		e := fn()
		mu.Lock()
		defer mu.Unlock()
		busy[app] = false
		if e != nil {
			notes[app] = e.Error()
		}
		if app == "github" {
			code = ""
		}
	}()
	return nil
}

var deviceCode = regexp.MustCompile(`\b[A-Z0-9]{4}-[A-Z0-9]{4}\b`)

type githubOutput struct{ buf []byte }

func (g *githubOutput) Write(b []byte) (int, error) {
	g.buf = append(g.buf, b...)
	if len(g.buf) > 2048 {
		g.buf = g.buf[len(g.buf)-2048:]
	}
	if id := deviceCode.Find(g.buf); len(id) > 0 {
		mu.Lock()
		code = string(id)
		notes["github"] = "Enter this code on GitHub"
		mu.Unlock()
	}
	return len(b), nil
}
func loginGithub() error {
	user, _, e := github()
	if e != nil {
		c, cancel := cmd("gh.exe", "auth", "login", "--hostname", "github.com", "--web", "--git-protocol", "https", "--skip-ssh-key")
		defer cancel()
		out := &githubOutput{}
		c.Stdout = out
		c.Stderr = out
		note("github", "Waiting for GitHub…")
		if c.Run() != nil {
			return errors.New("GitHub sign-in failed or timed out. Try again.")
		}
		user, _, e = github()
		if e != nil {
			return e
		}
	}
	return link("github", Account{Login: user, Grants: map[string]string{}})
}

var curated = map[string]string{"notion": "https://mcp.notion.com/mcp", "linear": "https://mcp.linear.app/mcp", "sentry": "https://mcp.sentry.dev/mcp", "slack": "https://mcp.slack.com/mcp", "figma": "https://mcp.figma.com/mcp"}

var remoteHostRe = regexp.MustCompile(`^[A-Za-z0-9.-]+\.[A-Za-z]{2,}$`)

func validRemoteURL(addr string) bool {
	u, e := url.Parse(addr)
	return e == nil && u.Scheme == "https" && strings.Contains(u.Hostname(), ".") && u.User == nil && u.RawQuery == "" && u.Fragment == "" && !strings.ContainsAny(u.Host, "[]:") && remoteHostRe.MatchString(u.Hostname())
}

func addRemote(app, addr string) error {
	if curated[app] != "" {
		addr = curated[app]
	} else if !strings.HasPrefix(app, "custom_") || !ident.MatchString(app) || len(app) > 50 {
		return errors.New("Invalid server name.")
	}
	if !validRemoteURL(addr) {
		return errors.New("Use a public HTTPS MCP endpoint without credentials or query strings.")
	}
	name := "wazi_" + app
	_, e := run(cliExeName(), "mcp", "add", "--global", "--url", addr, name)
	if e != nil {
		return errors.New("OpenCode could not add this server.")
	}
	if e = update(func(s *State) { s.Remote[app] = addr }); e != nil {
		return e
	}
	note(app, "Added · Open /mcp to check status or sign in")
	return nil
}
func remoteAuth(app string) error {
	s, e := read()
	if e != nil || s.Remote[app] == "" {
		return errors.New("Add this server first.")
	}
	_, e = run(cliExeName(), "mcp", "auth", "wazi_"+app)
	if e != nil {
		return errors.New("Interactive sign-in is not available in the background. Open /mcp in Wazi to finish setup.")
	}
	note(app, "Sign-in finished · Check /mcp")
	return nil
}
func registry(q string) ([]M, error) {
	if len(q) > 100 {
		return nil, errors.New("Search query too long.")
	}
	b, e := get("https://registry.modelcontextprotocol.io/v0.1/servers?limit=40&version=latest&search="+url.QueryEscape(q), "")
	if e != nil {
		return nil, e
	}
	var list struct {
		Servers []struct {
			Server struct {
				Name, Description string
				Remotes           []struct{ Type, URL string }
			}
		}
	}
	if json.NewDecoder(bytes.NewReader(b)).Decode(&list) != nil {
		return nil, errors.New("Registry unavailable.")
	}
	out := []M{}
	seen := map[string]bool{}
	for _, w := range list.Servers {
		for _, remote := range w.Server.Remotes {
			if remote.Type != "streamable-http" || !validRemoteURL(remote.URL) || strings.ContainsAny(remote.URL, "{}?#") || seen[remote.URL] {
				continue
			}
			seen[remote.URL] = true
			h := sha256.Sum256([]byte(remote.URL))
			out = append(out, M{"id": "custom_" + base64.RawURLEncoding.EncodeToString(h[:9]), "name": w.Server.Name, "desc": w.Server.Description, "url": remote.URL})
		}
	}
	return out, nil
}
