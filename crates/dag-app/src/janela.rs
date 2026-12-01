//! Ícone da janela, entregue à casca em `ConfigCasca::icone_janela` (junto do `id_app`).
//!
//! O compositor casa a janela com o `dag-app.desktop` pelo `app_id`; sem isso o KDE e o GNOME
//! mostram um ícone genérico (o "W" do Wayland) e agrupam mal na barra de tarefas.

use bancada_casca::egui;
use dag_platform_linux::atalho::PNG_256;

/// Decodifica um PNG RGBA de 8 bits em dados de ícone da janela.
///
/// # Errors
/// PNG inválido ou em formato de cor inesperado.
pub fn icone_de_png(bytes: &[u8]) -> Result<egui::IconData, png::DecodingError> {
    let mut decodificador = png::Decoder::new(std::io::Cursor::new(bytes));
    decodificador.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut leitor = decodificador.read_info()?;
    let mut buf = vec![0; leitor.output_buffer_size().unwrap_or(0)];
    let info = leitor.next_frame(&mut buf)?;
    buf.truncate(info.buffer_size());
    Ok(egui::IconData {
        rgba: buf,
        width: info.width,
        height: info.height,
    })
}

/// Ícone embutido da janela (PNG 256), ou `None` se não decodificar.
#[must_use]
pub fn icone_embutido() -> Option<egui::IconData> {
    icone_de_png(PNG_256).ok()
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn icone_embutido_decodifica_em_256() {
        let i = icone_de_png(PNG_256).unwrap();
        assert_eq!((i.width, i.height), (256, 256));
        assert_eq!(i.rgba.len(), 256 * 256 * 4);
        // Cantos transparentes (rounded square), centro opaco.
        assert_eq!(i.rgba[3], 0);
    }

    #[test]
    fn config_da_casca_leva_app_id_e_icone() {
        let c = crate::app::config();
        assert_eq!(
            c.id_app.as_deref(),
            Some(dag_platform_linux::atalho::ID_APP)
        );
        assert!(c.icone_janela.is_some());
    }
}
