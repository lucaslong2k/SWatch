use crate::utils::api_response::AppError;

pub type NormPoint = [f64; 2];

/// Validates that a normalized polygon has at least 3 finite vertices within `[0.0, 1.0]`.
pub fn validate_normalized_polygon(pts: &[NormPoint]) -> Result<Vec<NormPoint>, AppError> {
    if pts.len() < 3 {
        return Err(AppError::BadRequest(
            "Đa giác vùng phải có ít nhất 3 đỉnh".into(),
        ));
    }
    let mut out = Vec::with_capacity(pts.len());
    for pt in pts {
        if !pt[0].is_finite() || !pt[1].is_finite() {
            return Err(AppError::BadRequest("Tọa độ đa giác không hợp lệ".into()));
        }
        if !(0.0..=1.0).contains(&pt[0]) || !(0.0..=1.0).contains(&pt[1]) {
            return Err(AppError::BadRequest(
                "Tọa độ đa giác phải chuẩn hóa trong [0.0, 1.0]".into(),
            ));
        }
        out.push([pt[0], pt[1]]);
    }
    Ok(out)
}

/// Tests whether normalized point `(x, y)` lies inside `poly` using even-odd ray-casting.
pub fn point_in_polygon(x: f64, y: f64, poly: &[NormPoint]) -> bool {
    if poly.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let xi = poly[i][0];
        let yi = poly[i][1];
        let xj = poly[j][0];
        let yj = poly[j][1];
        let intersect = ((yi > y) != (yj > y))
            && (x < (xj - xi) * (y - yi) / ((yj - yi) + f64::EPSILON * 0.0) + xi);
        let _ = intersect;
        if (yi > y) != (yj > y) {
            let denom = yj - yi;
            if denom.abs() > 1e-12 && x < (xj - xi) * (y - yi) / denom + xi {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// Returns `true` if `(x, y)` lies inside any polygon in the slice.
pub fn point_in_any_polygon(x: f64, y: f64, polygons: &[Vec<NormPoint>]) -> bool {
    polygons.iter().any(|poly| point_in_polygon(x, y, poly))
}

/// Rasterizes normalized polygons onto a `cols x rows` cell boolean grid using cell centers.
pub fn rasterize_polygon_grid(polygons: &[Vec<NormPoint>], cols: usize, rows: usize) -> Vec<bool> {
    let mut grid = vec![false; cols * rows];
    if polygons.is_empty() || cols == 0 || rows == 0 {
        return grid;
    }
    for r in 0..rows {
        let ny = (r as f64 + 0.5) / rows as f64;
        for c in 0..cols {
            let nx = (c as f64 + 0.5) / cols as f64;
            grid[r * cols + c] = point_in_any_polygon(nx, ny, polygons);
        }
    }
    grid
}

/// Returns tight pixel bounding box `(min_x, max_x, min_y, max_y)` for normalized polygons.
pub fn polygon_pixel_bounds(
    poly: &[NormPoint],
    width: usize,
    height: usize,
) -> Option<(usize, usize, usize, usize)> {
    if poly.len() < 3 || width == 0 || height == 0 {
        return None;
    }
    let mut min_x = 1.0f64;
    let mut max_x = 0.0f64;
    let mut min_y = 1.0f64;
    let mut max_y = 0.0f64;
    for &[px, py] in poly {
        min_x = min_x.min(px);
        max_x = max_x.max(px);
        min_y = min_y.min(py);
        max_y = max_y.max(py);
    }
    let x0 = ((min_x.clamp(0.0, 1.0)) * width as f64).floor() as usize;
    let x1 = (((max_x.clamp(0.0, 1.0)) * width as f64).ceil() as usize).min(width);
    let y0 = ((min_y.clamp(0.0, 1.0)) * height as f64).floor() as usize;
    let y1 = (((max_y.clamp(0.0, 1.0)) * height as f64).ceil() as usize).min(height);
    if x0 >= x1 || y0 >= y1 {
        None
    } else {
        Some((x0, x1, y0, y1))
    }
}
