fn main() {
    // Manifeste de Tauri, plus Windows 10 et 11 déclarés comme dans l'exécutable d'Electron : sans cela, Windows
    // refuse notamment les fenêtres enfants superposées (bouton Agrandir natif, caption.rs). Pas d'accent dans le
    // fichier : Windows ne charge plus l'exécutable.
    let windows = tauri_build::WindowsAttributes::new().app_manifest(include_str!("windows-app-manifest.xml"));
    tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows)).expect("préparation de la compilation");
}
