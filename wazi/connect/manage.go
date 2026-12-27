package main

import (
	"context"
	_ "embed"
	"encoding/json"
	"errors"
	"net"
	"net/http"
	"strings"
	"sync/atomic"
	"time"
)

//go:embed index.html
var page []byte
var origin string
var secret = nonce()
var last atomic.Int64
var activeSrv atomic.Pointer[http.Server]

func manage() error {
	ln, e := net.Listen("tcp4", "127.0.0.1:0")
	if e != nil {
		return e
	}
	origin = "http://" + ln.Addr().String()
	srv := &http.Server{ReadHeaderTimeout: 5 * time.Second, ReadTimeout: 12 * time.Second, WriteTimeout: 90 * time.Second, IdleTimeout: 25 * time.Second}
	activeSrv.Store(srv)
	srv.Handler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Cache-Control", "no-store")
		w.Header().Set("Referrer-Policy", "no-referrer")
		w.Header().Set("X-Content-Type-Options", "nosniff")
		w.Header().Set("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
		if "http://"+r.Host != origin {
			http.Error(w, "Invalid host", 403)
			return
		}
		if r.Method == "GET" && r.URL.Path == "/" {
			w.Header().Set("Content-Type", "text/html; charset=utf-8")
			w.Write(page)
			return
		}
		if r.Method == "GET" && r.URL.Path == "/callback" {
			callback(w, r)
			return
		}
		if r.Method != "POST" || r.URL.Path != "/api" || r.Header.Get("Origin") != origin || r.Header.Get("X-Wazi") != secret {
			http.Error(w, "Forbidden", 403)
			return
		}
		last.Store(time.Now().Unix())
		var q struct{ Action, App, Data, Tool string }
		if json.NewDecoder(http.MaxBytesReader(w, r.Body, 65536)).Decode(&q) != nil {
			http.Error(w, "Invalid request", 400)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		out, e := action(q.Action, q.App, q.Data, q.Tool)
		if e != nil {
			out = M{"error": e.Error()}
		}
		json.NewEncoder(w).Encode(out)
	})
	last.Store(time.Now().Unix())
	go func() {
		for range time.Tick(time.Minute) {
			if time.Now().Unix()-last.Load() > 1200 {
				srv.Close()
				return
			}
		}
	}()
	if e = browse(origin + "/#" + secret); e != nil {
		ln.Close()
		return e
	}
	if e = srv.Serve(ln); e == http.ErrServerClosed {
		return nil
	}
	return e
}
func action(which, app, data, tool string) (any, error) {
	s, e := read()
	if e != nil {
		return nil, e
	}
	switch which {
	case "status":
		accounts := M{}
		for k, v := range s.Accounts {
			accounts[k] = M{"login": v.Login, "grants": v.Grants}
		}
		mu.Lock()
		defer mu.Unlock()
		notices := map[string]string{}
		for k, v := range notes {
			notices[k] = v
		}
		working := map[string]bool{}
		for k, v := range busy {
			working[k] = v
		}
		return M{"accounts": accounts, "remote": s.Remote, "apps": curated, "tools": catalog, "configured": s.ID != "", "notes": notices, "busy": working, "code": code}, nil
	case "templates":
		return templates(data, "")
	case "registry":
		return registry(strings.TrimSpace(data))
	case "remote":
		return M{}, job(app, func() error { return addRemote(app, data) })
	case "auth":
		return M{}, job(app, func() error { return remoteAuth(app) })
	case "check":
		return M{}, job(app, func() error {
			if e := check(s, app); e != nil {
				return e
			}
			note(app, "Verified just now")
			return nil
		})
	case "register":
		return M{}, job("setup", func() error {
			if e := register(); e != nil {
				return e
			}
			note("setup", "Registered · Reload configuration in Wazi")
			return nil
		})
	case "link":
		if app == "github" {
			return M{}, job(app, loginGithub)
		}
		if scopes[app] != "" {
			url, e := connectGoogle(app, data)
			return M{"url": url}, e
		}
	case "remove":
		if _, ok := s.Accounts[app]; ok {
			note(app, "Disconnected locally")
			return M{}, update(func(v *State) {
				delete(v.Accounts, app)
				if len(v.Accounts) == 0 || (len(v.Accounts) == 1 && v.Accounts["github"].Login != "") {
					v.ID = ""
					v.Secret = ""
				}
			})
		}
	case "remove_remote":
		if _, ok := s.Remote[app]; ok {
			note(app, "Removed from Wazi · Remove in /mcp if still listed")
			return M{}, update(func(v *State) {
				delete(v.Remote, app)
			})
		}
	case "grant":
		if data != "ask" && data != "allow" && data != "off" {
			break
		}
		for _, t := range catalog {
			if t.App == app && t.Name == tool {
				return M{}, update(func(v *State) {
					a, ok := v.Accounts[app]
					if ok {
						if a.Grants == nil {
							a.Grants = map[string]string{}
						}
						a.Grants[tool] = data
						v.Accounts[app] = a
					}
				})
			}
		}
	case "quit":
		go func() {
			time.Sleep(250 * time.Millisecond)
			if srv := activeSrv.Load(); srv != nil {
				ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
				defer cancel()
				_ = srv.Shutdown(ctx)
			}
		}()
		return M{}, nil
	}
	return nil, errors.New("Unavailable action.")
}
