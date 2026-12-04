/**
 * ГЕНЕРАТОР ЗОЛОТОГО КОРПУСА для порта астролога на Rust.
 *
 * ЗАПУСК (deno.exe из bins приложения):
 *   deno run --allow-read --allow-write \
 *     src-tauri/tests/fixtures/astrologist/generate_golden.ts
 *
 * Пишет `golden.json` рядом с собой. Корпус — ЭТАЛОН ТЕКУЩЕЙ TS-РЕАЛИЗАЦИИ:
 * Rust-порт обязан совпасть с ним в объявленном допуске (см. Rust-тест).
 *
 * Что именно замеряется: ровно те величины, которые даёт astronomy.js плюс
 * формулы тула, то есть всё, что Rust обязан воспроизвести:
 *   • jd_ut / jd_et (julday + ΔT Espenak-Meeus);
 *   • айанамша Lahiri (активная система) и Surya Siddhanta (переключаемая);
 *   • GAST (SiderealTime) и истинная наклонность эклиптики (e_tilt.tobl);
 *   • тропические геоцентрические эклиптические долготы 7 тел + суточные
 *     скорости (через ±12 ч, как в calc_chart);
 *   • средний лунный узел (Meeus 47.7 — эквивалент SE_MEAN_NODE);
 *   • ARMС и тропический асцендент.
 *
 * ПУТИ: TS-эталон уехал в `archive/agent_tools/` (04.12.2026, L4-порт на Rust
 * закрыт). Скрипт нужен только для ПЕРЕ-генерации эталона и читает архив.
 *
 * ВАЖНО про дублирование: полином среднего узла повторён здесь дословно из
 * `calc_chart.ts` (он там не экспортирован). Это тот же Meeus 47.7 — если
 * формулы разойдутся, разойдутся и числа, и Rust-тест это покажет.
 */

import {
    J2000,
    DEG_TO_RAD,
    degnorm,
    julday,
    jdUtToJdEt,
} from "../../../../archive/agent_tools/astrologist/tools/ephemeris_time.ts";
import {
    ayanamsaLahiri,
    ayanamsaSuryaSiddhanta,
} from "../../../../archive/agent_tools/astrologist/tools/ayanamsa.ts";
import { tropicalAscendant } from "../../../../archive/agent_tools/astrologist/tools/houses.ts";
import {
    AstroTime,
    e_tilt,
    SiderealTime,
    GeoVector,
    Ecliptic,
    Body,
} from "../../../../archive/agent_tools/astrologist/tools/vendor/astronomy.js";

function mkTime(jdUt: number, jdEt: number): any {
    const time = new AstroTime(jdUt - J2000);
    time.tt = jdEt - J2000;
    return time;
}

const BODIES: { key: string; astro: any }[] = [
    { key: "Sun", astro: Body.Sun },
    { key: "Moon", astro: Body.Moon },
    { key: "Mars", astro: Body.Mars },
    { key: "Mercury", astro: Body.Mercury },
    { key: "Jupiter", astro: Body.Jupiter },
    { key: "Venus", astro: Body.Venus },
    { key: "Saturn", astro: Body.Saturn },
];

/** Порт дословно из calc_chart.ts (`meanNodeLongitude`). */
function meanNodeLongitude(jdEt: number): number {
    const T = (jdEt - 2451545.0) / 36525.0;
    return (
        125.0445479 -
        1934.1362891 * T +
        0.0020754 * T * T +
        (T * T * T) / 467441.0 -
        (T * T * T * T) / 60616000.0
    );
}

function tropicalLongitude(body: any, jdUt: number, jdEt: number): number {
    const vec = GeoVector(body, mkTime(jdUt, jdEt), true);
    return Ecliptic(vec).elon;
}

interface Case {
    year: number;
    month: number;
    day: number;
    hour_local: number;
    tz_offset: number;
    lon_east: number;
    lat_north: number;
}

function buildCases(): Case[] {
    const cases: Case[] = [];
    // Каждые 2 года 1900..2100: широта/долгота/пояс меняются, чтобы корпус
    // не выродился в одну точку мира.
    let idx = 0;
    for (let year = 1900; year <= 2100; year += 2) {
        const lon = ((idx * 37) % 360) - 180;
        const lat = ((idx * 23) % 140) - 70;
        const tz = Math.round(lon / 15);
        cases.push({
            year,
            month: (idx % 12) + 1,
            day: (idx % 27) + 1,
            hour_local: (idx % 24) + 0.5,
            tz_offset: tz,
            lon_east: lon,
            lat_north: lat,
        });
        idx++;
    }
    // Края и особые условия.
    cases.push({ year: 1900, month: 1, day: 1, hour_local: 0, tz_offset: 0, lon_east: 0, lat_north: 0 });
    cases.push({ year: 2100, month: 12, day: 31, hour_local: 23.5, tz_offset: 0, lon_east: 0, lat_north: 0 });
    cases.push({ year: 2026, month: 12, day: 4, hour_local: 12, tz_offset: 3, lon_east: 37.6, lat_north: 55.75 });
    cases.push({ year: 2026, month: 6, day: 21, hour_local: 3, tz_offset: 2, lon_east: 18.95, lat_north: 69.65 });
    cases.push({ year: 2026, month: 6, day: 21, hour_local: 3, tz_offset: 10, lon_east: 151.2, lat_north: -33.87 });
    cases.push({ year: 1985, month: 3, day: 15, hour_local: 22.25, tz_offset: -5, lon_east: -74.0, lat_north: 40.7 });
    return cases;
}

function computeCase(input: Case) {
    // Местное время → UT (как jhd_parser: julianDayUt от UT-часа).
    const hourUt = input.hour_local - input.tz_offset;
    const jdUt = julday(input.year, input.month, input.day, hourUt);
    const jdEt = jdUtToJdEt(jdUt);
    const time = mkTime(jdUt, jdEt);

    const gastHours = SiderealTime(time);
    const obliquityTrue = e_tilt(time).tobl;
    const armc = degnorm(gastHours * 15.0 + input.lon_east);
    const ascendantTropical = tropicalAscendant(
        armc,
        obliquityTrue * DEG_TO_RAD,
        input.lat_north,
    );

    const tropical: Record<string, { lon: number; speed: number }> = {};
    for (const body of BODIES) {
        const lonCenter = tropicalLongitude(body.astro, jdUt, jdEt);
        const lonBefore = tropicalLongitude(body.astro, jdUt - 0.5, jdEt - 0.5);
        const lonAfter = tropicalLongitude(body.astro, jdUt + 0.5, jdEt + 0.5);
        tropical[body.key] = { lon: lonCenter, speed: lonAfter - lonBefore };
    }

    return {
        input,
        jd_ut: jdUt,
        jd_et: jdEt,
        ayanamsa_lahiri: ayanamsaLahiri(jdUt),
        ayanamsa_surya_siddhanta: ayanamsaSuryaSiddhanta(jdUt),
        gast_hours: gastHours,
        obliquity_true_deg: obliquityTrue,
        armc,
        ascendant_tropical: ascendantTropical,
        mean_node_tropical: meanNodeLongitude(jdEt),
        tropical,
    };
}

const golden = {
    generated_at: new Date().toISOString(),
    source: "archive/agent_tools/astrologist/tools (TS, drik/Lahiri) — эталон ДО порта",
    note: "Тропические долготы/скорости в градусах; скорости — конечная разность через ±12 ч, как в calc_chart.",
    cases: buildCases().map(computeCase),
};

const outPath = new URL("./golden.json", import.meta.url);
await Deno.writeTextFile(outPath, JSON.stringify(golden, null, 1) + "\n");
console.log(`golden.json: ${golden.cases.length} дат → ${outPath.pathname}`);
