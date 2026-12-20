# Textes de la démo Carte (https://daybrite.dev/docs/how-to/localization).

app_title = Démo carte

source_liberty = OpenFreeMap Liberty
source_bright = OpenFreeMap Bright
source_positron = OpenFreeMap Positron
source_fiord = OpenFreeMap Fiord
source_dark = OpenFreeMap Dark
source_colorful = VersaTiles Colorful
source_colorful_dark = VersaTiles Colorful sombre
source_sample = Exemple intégré
source_liberty_offline = Liberty, enregistré (hors ligne)

language_default = Langue de la carte

zoom_in = +
zoom_out = −

fly = Voler
fit = Cadrer
rotate = Tourner
north = Nord
bearing_north = Nord en haut
bearing = Cap { $degrees }°

tap_prompt = Touchez la carte
tap_marker = Repère : { $title }
tap_feature = { $layer } : { $name } ({ $count } éléments)
tap_nothing = Rien ici

status_loading = Chargement
status_ready = Prêt
status_failed = Échec : { $reason }
position = { $lat }, { $lng } au zoom { $zoom }
frame = { $tiles } tuiles dessinées, { $labels } étiquettes, { $pending } en chargement

perf_live = Processeur { $cpu } %, mémoire { $memory } Mo, canevas { $canvas } images/s
benchmark = Mesurer
benchmark_running = Parcours de la carte, encore { $seconds } s
benchmark_result = { $provider } : { $fps } images/s à l’écran, canevas { $canvas }/s, processeur { $cpu } %, mémoire { $memory } Mo

# Map provider selection and setup.
map_provider_osm = OpenStreetMap
map_provider_apple = Apple Maps
map_provider_google = Google Maps
map_missing_api_key = Configurez une clé API Google Maps pour cette application Android.
map_play_services_unavailable = Google Maps nécessite les services Google Play.
map_load_failed = Impossible de charger la carte. Vérifiez la connexion et la configuration du fournisseur.

language_name =
    { $code ->
        [am] Amharique
        [ar] Arabe
        [az] Azéri
        [be] Biélorusse
        [bg] Bulgare
        [br] Breton
        [bs] Bosniaque
        [ca] Catalan
        [co] Corse
        [cs] Tchèque
        [cy] Gallois
        [da] Danois
        [de] Allemand
        [el] Grec
        [en] Anglais
        [eo] Espéranto
        [es] Espagnol
        [et] Estonien
        [eu] Basque
        [fi] Finnois
        [fr] Français
        [fy] Frison
        [ga] Irish
        [gd] Gaélique écossais
        [he] Hébreu
        [hi] Hindi
        [hr] Croate
        [hu] Hongrois
        [hy] Arménien
        [id] Indonésien
        [is] Islandais
        [it] Italien
        [ja] Japonais
        [ka] Géorgien
        [kk] Kazakh
        [kn] Kannada
        [ko] Coréen
        [ku] Kurde
        [la] Latin
        [lb] Luxembourgeois
        [lt] Lituanien
        [lv] Letton
        [mk] Macédonien
        [ml] Malayalam
        [mt] Maltais
        [nl] Néerlandais
        [no] Norvégien
        [oc] Occitan
        [pl] Polonais
        [pt] Portugais
        [rm] Romanche
        [ro] Roumain
        [ru] Russe
        [sk] Slovaque
        [sl] Slovène
        [sq] Albanais
        [sr] Serbe
        [sv] Suédois
        [ta] Tamoul
        [te] Télougou
        [th] Thaï
        [tr] Turc
        [uk] Ukrainien
        [vi] Vietnamien
        [zh] Chinois
       *[other] { $code }
    }
sight_island_center = Centre de l’île
sight_east_coast = Côte est
sight_trafalgar_square = Trafalgar Square
sight_elizabeth_tower = Tour Elizabeth
world_tour = Tour du monde
world_tour_stop = { $name }, { $index } sur { $count }
