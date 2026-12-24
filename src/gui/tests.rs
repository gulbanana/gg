use super::{app_url, is_same_origin, title_candidates};
use tauri::Url;

const UNIX_APP: &str = "tauri://localhost";
const WINDOWS_APP: &str = "http://tauri.localhost";
const DEV_APP: &str = "http://localhost:6973";

fn can_navigate(app: &str, url: &str) -> bool {
    is_same_origin(&Url::parse(url).unwrap(), &Url::parse(app).unwrap())
}

#[test]
fn title_candidates_no_workspace() {
    assert_eq!(title_candidates(None), vec!["GG - Gui for JJ"]);
}

#[test]
#[cfg(unix)]
fn title_candidates_elide_leading_directories() {
    assert_eq!(
        title_candidates(Some("/opt/src/foo/bar")),
        vec![
            "GG - /opt/src/foo/bar",
            "GG - …/src/foo/bar",
            "GG - …/foo/bar",
            "GG - bar",
        ]
    );
}

#[test]
#[cfg(unix)]
fn title_candidates_abbreviate_home() {
    let home = etcetera::home_dir().unwrap();
    let path = home.join("Documents/Agile/framework");
    let path = path.to_str().unwrap();

    assert_eq!(
        title_candidates(Some(path)),
        vec![
            format!("GG - {path}"),
            String::from("GG - ~/Documents/Agile/framework"),
            String::from("GG - …/Agile/framework"),
            String::from("GG - framework"),
        ]
    );
}

#[test]
#[cfg(unix)]
fn title_candidates_root() {
    assert_eq!(title_candidates(Some("/")), vec!["GG - /"]);
}

#[test]
fn app_url_matches_platform() {
    let expected = if cfg!(windows) { WINDOWS_APP } else { UNIX_APP };
    assert_eq!(app_url(None), Url::parse(expected).unwrap());
}

#[test]
fn app_url_prefers_dev_server() {
    let dev = Url::parse("http://localhost:1234").unwrap();
    assert_eq!(app_url(Some(&dev)), dev);
}

#[test]
fn navigation_allows_frontend() {
    for app in [UNIX_APP, WINDOWS_APP, DEV_APP] {
        for path in ["", "/", "/index.html", "/?t=123#top"] {
            let url = format!("{app}{path}");
            assert!(can_navigate(app, &url), "{app} refused {url}");
        }
    }
}

#[test]
fn navigation_refuses_foreign_urls() {
    for app in [UNIX_APP, WINDOWS_APP, DEV_APP] {
        for url in [
            "file:///x.html",
            "file://localhost/x.html",
            "https://evil.com",
            "http://tauri.localhost.evil.com",
            "http://tauri.localhost@evil.com",
            "http://localhost:6973@evil.com",
            "http://evil.com/tauri.localhost",
            "https://tauri.localhost",
            "http://tauri.localhost:8080",
            "http://localhost",
            "https://localhost:6973",
            "http://127.0.0.1:6973",
            "tauri://evil.com",
            "tauri://localhost@evil.com",
            "tauri://localhost:8080",
            "data:text/html,x",
            "blob:tauri://localhost/x",
            "javascript:x",
            "about:blank",
        ] {
            assert!(!can_navigate(app, url), "{app} allowed {url}");
        }
    }
}

// http://tauri.localhost is only served by tauri on windows - elsewhere, it's whatever has port 80
#[test]
fn navigation_refuses_other_apps() {
    for app in [UNIX_APP, WINDOWS_APP, DEV_APP] {
        for other in [UNIX_APP, WINDOWS_APP, DEV_APP] {
            assert_eq!(can_navigate(app, other), app == other, "{app} -> {other}");
        }
    }
}
