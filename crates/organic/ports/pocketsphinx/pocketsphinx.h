/* For programs written for versions before 5: this header was here, and
 * options were a cmd_ln_t made from a command line. */
#ifndef POCKETSPHINX_BEFORE_5_H
#define POCKETSPHINX_BEFORE_5_H

#include "../pocketsphinx.h"

#ifdef __cplusplus
extern "C" {
#endif

typedef ps_config_t cmd_ln_t;

/* argv is "-name", "value" pairs; one without a value is left out. */
static inline cmd_ln_t *cmd_ln_parse_r(cmd_ln_t *config, ps_arg_t const *defn, int argc, char *argv[], int strict)
{
    int i, ok = 1;
    if (!config)
        config = ps_config_init(defn);
    for (i = 0; config && i + 1 < argc; i += 2)
        if (argv[i] && argv[i + 1] && !ps_config_set_str(config, argv[i] + (*argv[i] == '-'), argv[i + 1]))
            ok = 0;
    if (!ok && strict) {
        ps_config_free(config);
        return NULL;
    }
    return config;
}

static inline int cmd_ln_free_r(cmd_ln_t *config)
{
    return ps_config_free(config);
}

#ifdef __cplusplus
}
#endif
#endif
