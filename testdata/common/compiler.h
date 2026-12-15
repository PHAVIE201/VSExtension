#ifndef COMPILER_H
#define COMPILER_H
/* AUTOSAR style compiler abstraction (self-written minimal version) */
#define AUTOMATIC
#define FUNC(rettype, memclass) rettype
#define VAR(vartype, memclass) vartype
#define CONST(consttype, memclass) const consttype
#define P2VAR(ptrtype, memclass, ptrclass) ptrtype *
#define P2CONST(ptrtype, memclass, ptrclass) const ptrtype *
#define STATIC static
#endif
